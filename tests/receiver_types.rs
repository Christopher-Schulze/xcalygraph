//! Calls and value uses reach their declaration through the type of the receiver: inherited over
//! several levels, behind an alias, returned by a call or bound by a dynamic import.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

/// Targets of `show NAME` as `name path:line`; the output writes a repeated path once.
fn targets(root: &Path, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let mut path = String::new();
    let mut found = Vec::new();
    for line in String::from_utf8(output.stdout)?.lines() {
        let Some(target) = line.trim_start().strip_prefix("> ") else {
            continue;
        };
        let mut words = target.split(' ');
        let (Some(name), Some(place)) = (words.next(), words.next()) else {
            continue;
        };
        let (file, line) = place.rsplit_once(':').unwrap_or((place, ""));
        if !file.is_empty() {
            file.clone_into(&mut path);
        }
        let member = name.rsplit('.').next().unwrap_or(name);
        found.push(format!("{member} {path}:{line}"));
    }
    Ok(found)
}

fn write(root: &Path, files: &[(&str, &str)]) -> TestResult {
    for (path, content) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    Ok(())
}

/// `caller` reaches exactly the expected members (name and place), whatever else it uses.
fn assert_members(root: &Path, caller: &str, expected: &[&str], absent: &[&str]) -> TestResult {
    let lines = targets(root, caller)?;
    for member in expected {
        assert!(
            lines.iter().any(|line| line.contains(member)),
            "{caller} misses {member}: {lines:?}"
        );
    }
    for member in absent {
        assert!(
            !lines.iter().any(|line| line.contains(member)),
            "{caller} must not reach {member}: {lines:?}"
        );
    }
    Ok(())
}

const LIBRARY: &str = "export declare class Core { fetch(url: string): string }
export declare class Api extends Core {
  request(url: string): string
  chain(): this
}
export class Mid extends Api { mid() {} }
export class Leaf extends Mid { leaf() {} }
export interface Pool { run(work: () => void): Promise<Pool>; drain(): void }
export interface Router<T> { add(path: string, handler: T): void }
export class Other { run() {} request() {} leaf() {} add() {} fetch() {} }
";

#[test]
fn typescript_receivers_reach_members_through_their_declared_types() -> TestResult {
    let root = support::exclusive_dir("receiver-typescript")?;
    write(
        &root,
        &[
            ("lib.ts", LIBRARY),
            (
                "api.ts",
                "import type { Api as ApiType, Core, Pool } from './lib';
export type Same = ApiType;
export type Both = Readonly<ApiType> & { extra: number };
export type Either = ApiType | Core;
export const createPool = ({ size }: { size?: number } = {}): Pool => null as any;
export function maker(): Pool { return null as any; }
",
            ),
            (
                "use.ts",
                "import { createPool, maker } from './api';
import type { Both, Either, Same } from './api';
import { Leaf } from './lib';
import type { Api, Pool, Router } from './lib';
export function deep(value: Leaf) { value.leaf(); value.request('a'); value.fetch('b'); }
export function aliased(value: Same) { value.request('a'); }
export function joined(value: Both) { value.request('a'); }
export function either(value: Either) { value.request('a'); }
export function pooled() { const pool = createPool(); pool.run(() => {}); }
export async function awaited() { (await maker().run(() => {})).drain(); }
export function chained() { new Leaf().chain().leaf(); }
export function reassigned() { let router: Router<string>; router = unknown(); router.add('a', 'b'); }
export function rebound() { let value: any; value = new Leaf(); value.leaf(); }
export function nested() { const inner = (): Pool => null as any; const own = nested(); own.run(); }
",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        (
            "deep",
            &["leaf lib.ts:7", "request lib.ts:3", "fetch lib.ts:1"][..],
            &["lib.ts:10"][..],
        ),
        ("aliased", &["request lib.ts:3"], &["lib.ts:10"]),
        ("joined", &["request lib.ts:3"], &["lib.ts:10"]),
        // A union proves no single member owner.
        ("either", &[], &["lib.ts:10"]),
        ("pooled", &["run lib.ts:8"], &["lib.ts:10"]),
        (
            "awaited",
            &["run lib.ts:8", "drain lib.ts:8"],
            &["lib.ts:10"],
        ),
        ("chained", &["leaf lib.ts:7"], &["lib.ts:10"]),
        ("reassigned", &["add lib.ts:9"], &["lib.ts:10"]),
        ("rebound", &["leaf lib.ts:7"], &["lib.ts:10"]),
        // The result of an inner function is not the result of the outer one.
        ("nested", &[], &["run lib.ts"]),
    ] {
        assert_members(&root, caller, expected, absent)?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn dynamic_imports_bind_the_names_around_them() -> TestResult {
    let root = support::exclusive_dir("receiver-dynamic-import")?;
    write(
        &root,
        &[
            (
                "page.ts",
                "export function render() {}\nexport function stop() {}\n",
            ),
            (
                "decoy.ts",
                "export function render() {}\nexport function stop() {}\n",
            ),
            (
                "use.ts",
                "export async function named() { const { render, stop: halt } = await import('./page'); render(); halt(); }
export async function whole() { const page = await import('./page'); page.render(); }
",
            ),
            (
                "conflict.ts",
                "export async function first() { const { render } = await import('./page'); render(); }
export async function second() { const { render } = await import('./decoy'); render(); }
",
            ),
        ],
    )?;
    assert_members(
        &root,
        "named",
        &["render page.ts:1", "stop page.ts:2"],
        &["decoy.ts"],
    )?;
    assert_members(&root, "whole", &["render page.ts:1"], &["decoy.ts"])?;
    // Two meanings of one name in a file prove neither.
    assert_members(&root, "first", &[], &["decoy.ts"])?;
    assert_members(&root, "second", &[], &["render page.ts"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn module_type_arguments_keep_the_declarations_around_them() -> TestResult {
    let root = support::exclusive_dir("receiver-module-argument")?;
    write(
        &root,
        &[
            ("lib.ts", LIBRARY),
            (
                "use.ts",
                "import { Leaf } from './lib';
mock('./lib', async (load) => { const all = await load<typeof import('./lib')>(); return all; });
export function after() { const value = new Leaf(); value.leaf(); }
",
            ),
        ],
    )?;
    assert_members(&root, "after", &["leaf lib.ts:7"], &["lib.ts:10"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn expressions_use_the_values_they_name() -> TestResult {
    let root = support::exclusive_dir("receiver-values")?;
    write(
        &root,
        &[
            (
                "lib.ts",
                "export class Failure extends Error {}
export enum Level { Low, High }
export const db = { name: 'a' };
export interface Shape { side: number }
export function legacy() {}
",
            ),
            (
                "use.ts",
                "import { Failure, Level, db, legacy } from './lib';
export function check(error: unknown) { return error instanceof Failure; }
export function level() { return Level.High; }
export function label() { return `${db.name}`; }
export function install() { legacy.prototype.run = 1; }
export function shadow(db: string) { return db.length; }
const Shape = 1;
export function local() { return Shape + 1; }
",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        ("check", &["Failure lib.ts:1"][..], &[][..]),
        ("level", &["Level lib.ts:2"], &[]),
        ("label", &["db lib.ts:3"], &[]),
        ("install", &["legacy lib.ts:5"], &[]),
        ("shadow", &[], &["db lib.ts"]),
        // An interface is never the value an expression names.
        ("local", &["Shape use.ts:7"], &["Shape lib.ts"]),
    ] {
        assert_members(&root, caller, expected, absent)?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn inherited_members_are_found_over_several_levels() -> TestResult {
    let root = support::exclusive_dir("receiver-inheritance")?;
    write(
        &root,
        &[
            (
                "a.py",
                "class A:\n    def go(self): pass\nclass B(A): pass\nclass C(B): pass\nclass D(C):\n    def run_py(self): self.go()\nclass Decoy:\n    def go(self): pass\n",
            ),
            (
                "src/X.java",
                "package p;\nclass A { void go() {} }\nclass B extends A {}\nclass C extends B {}\nclass D extends C { void runJava() { go(); } }\nclass Decoy { void go() {} }\n",
            ),
            (
                "c.cs",
                "class A { public void Go() {} }\nclass B : A {}\nclass C : B {}\nclass D : C { void RunSharp() { this.Go(); } }\nclass Decoy { public void Go() {} }\n",
            ),
            (
                "p.php",
                "<?php\nclass A { function go() {} }\nclass B extends A {}\nclass C extends B {}\nclass D extends C { function runPhp() { $this->go(); } }\nclass Decoy { function go() {} }\n",
            ),
            // The nearest declaration wins over the one above it.
            (
                "near.py",
                "class Top:\n    def pick(self): pass\nclass Middle(Top):\n    def pick(self): pass\nclass Low(Middle): pass\nclass Lowest(Low):\n    def run_near(self): self.pick()\n",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        ("run_py", "go a.py:2", "go a.py:8"),
        ("runJava", "go src/X.java:2", "go src/X.java:6"),
        ("RunSharp", "Go c.cs:1", "Go c.cs:5"),
        ("runPhp", "go p.php:2", "go p.php:6"),
        ("run_near", "pick near.py:4", "pick near.py:2"),
    ] {
        assert_members(&root, caller, &[expected], &[absent])?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn a_method_name_alone_never_crosses_into_another_language() -> TestResult {
    let root = support::exclusive_dir("receiver-languages")?;
    write(
        &root,
        &[
            (
                "job.rb",
                "class Job\n  def start_ruby(x)\n    x.recalibrate\n  end\nend\n",
            ),
            (
                "tool.kt",
                "package t\n\nclass Tool {\n    fun recalibrate() {}\n}\n",
            ),
            (
                "page.html",
                "<script>\nfunction startPage(x) { x.realign(); }\n</script>\n",
            ),
            ("lib.js", "export class Panel { realign() {} }\n"),
        ],
    )?;
    assert_members(&root, "start_ruby", &[], &["recalibrate tool.kt"])?;
    // The inline script of a page is JavaScript.
    assert_members(&root, "startPage", &["realign lib.js:1"], &[])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn superclass_calls_reach_the_inherited_member() -> TestResult {
    let root = support::exclusive_dir("receiver-superclass")?;
    // Per language: a member two levels up, a class overriding it and a decoy with the same names.
    write(
        &root,
        &[
            (
                "c.cs",
                "class A { public virtual void Go() {}\npublic void Up() {} }\nclass M : A {}\nclass B : M { void FromSharp() { base.Go(); this.Up(); }\npublic override void Go() {} }\nclass Decoy { public void Go() {}\npublic void Up() {} }\n",
            ),
            (
                "d.dart",
                "class A2 { void go() {}\nvoid up() {} }\nclass M2 extends A2 {}\nclass B2 extends M2 { void fromDart() { super.go(); this.up(); }\nvoid go() {} }\nclass Decoy2 { void go() {}\nvoid up() {} }\n",
            ),
            (
                "t.ts",
                "class A { go() {}\nup() {} }\nclass M extends A {}\nclass B extends M { fromScript() { super.go(); this.up(); }\ngo() {} }\nclass Decoy { go() {}\nup() {} }\n",
            ),
            (
                "src/X.java",
                "class A { void go() {}\nvoid up() {} }\nclass M extends A {}\nclass B extends M { void fromJava() { super.go(); this.up(); }\nvoid go() {} }\nclass Decoy { void go() {}\nvoid up() {} }\n",
            ),
            (
                "p.php",
                "<?php class A { function go() {}\nfunction up() {} }\nclass M extends A {}\nclass B extends M { function fromPhp() { parent::go(); $this->up(); }\nfunction go() {} }\nclass Decoy { function go() {}\nfunction up() {} }\n",
            ),
            (
                "s.scala",
                "class A3 { def go(): Unit = {}\ndef up(): Unit = {} }\nclass M3 extends A3 {}\nclass B3 extends M3 { def fromScala(): Unit = { super.go(); this.up() }\noverride def go(): Unit = {} }\nclass Decoy3 { def go(): Unit = {}\ndef up(): Unit = {} }\n",
            ),
            (
                "s.swift",
                "class A { func go() {}\nfunc up() {} }\nclass M: A {}\nclass B: M { func fromSwift() { super.go(); self.up() }\noverride func go() {} }\nclass Decoy { func go() {}\nfunc up() {} }\n",
            ),
        ],
    )?;
    for (caller, file, go, up) in [
        ("FromSharp", "c.cs", "Go", "Up"),
        ("fromDart", "d.dart", "go", "up"),
        ("fromScript", "t.ts", "go", "up"),
        ("fromJava", "src/X.java", "go", "up"),
        ("fromPhp", "p.php", "go", "up"),
        ("fromScala", "s.scala", "go", "up"),
        ("fromSwift", "s.swift", "go", "up"),
    ] {
        let line = |name: &str, line: u32| format!("{name} {file}:{line}");
        assert_members(
            &root,
            caller,
            &[&line(go, 1), &line(up, 2)],
            &[&line(go, 5), &line(go, 6), &line(up, 7)],
        )?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// The type of a field is looked up in its class: the nested type there comes before one of the
/// same name in another class.
#[test]
fn a_field_has_the_nested_type_of_its_own_class() -> TestResult {
    let root = support::exclusive_dir("receiver-nested-field")?;
    write(
        &root,
        &[
            (
                "p/Maps.java",
                "package p;\nclass Maps<K> {\n  private final Pick<K> pick = null;\n  static final Pick<String> FIRST = null;\n  void fromMaps() { pick.ready(); }\n  void throughThis() { this.pick.ready(); }\n  void constant() { FIRST.ready(); }\n  private static class Pick<K> {\n    boolean ready() { return true; }\n  }\n}\n",
            ),
            (
                "p/Sets.java",
                "package p;\nclass Sets {\n  private Pick pick;\n  void fromSets() { pick.ready(); }\n  static class Pick {\n    boolean ready() { return true; }\n  }\n}\n",
            ),
            (
                "g/Lists.groovy",
                "package g\nclass Lists {\n  Pick pick\n  void fromLists() { pick.ready() }\n  static class Pick {\n    boolean ready() { true }\n  }\n}\n",
            ),
        ],
    )?;
    let maps = "ready p/Maps.java:9";
    let sets = "ready p/Sets.java:6";
    for caller in ["fromMaps", "throughThis", "constant"] {
        assert_members(&root, caller, &[maps], &[sets])?;
    }
    assert_members(&root, "fromSets", &[sets], &[maps])?;
    assert_members(
        &root,
        "fromLists",
        &["ready g/Lists.groovy:6"],
        &[maps, sets],
    )?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// The body of an anonymous class calls the methods of the class behind `new`: after its own, before
/// those of the class around it.
#[test]
fn an_anonymous_class_inherits_from_the_class_behind_new() -> TestResult {
    let root = support::exclusive_dir("receiver-anonymous-base")?;
    write(
        &root,
        &[
            (
                "p/Plan.java",
                "package p;\npublic abstract class Plan {\n  protected Link bind(Key key) { return null; }\n  protected Link bind(Class<?> type) { return null; }\n  protected void note(String text) {}\n  protected void configure() {}\n}\nclass Key {}\ninterface Link {\n  Link to(Class<?> type);\n}\n",
            ),
            (
                "q/Use.java",
                "package q;\nimport p.Plan;\nclass Use {\n  void note(String text) {}\n  void help() {}\n  void run(Plan plan) {}\n  void start() {\n    run(new Plan() {\n      @Override protected void configure() { bind(Use.class).to(Use.class); note(\"}\"); help(); }\n    });\n    note(\"outside\");\n  }\n  Plan held = new Plan() {\n    void inner() { note(\"a\"); }\n    protected void note(String text) {}\n  };\n}\n",
            ),
            (
                "g/Build.groovy",
                "package g\nimport p.Plan\nclass Build {\n  Plan make() {\n    return new Plan() {\n      void grown() { note('x') }\n    }\n  }\n}\n",
            ),
        ],
    )?;
    let (own, base) = ("note q/Use.java:4", "note p/Plan.java:5");
    assert_members(
        &root,
        "Use.start.configure",
        &[
            "bind p/Plan.java:4",
            "to p/Plan.java:10",
            base,
            "help q/Use.java:5",
        ],
        &["bind p/Plan.java:3", own],
    )?;
    assert_members(&root, "Use.start", &[own], &[base])?;
    assert_members(&root, "inner", &["note q/Use.java:15"], &[own, base])?;
    assert_members(&root, "grown", &[base], &[own])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// A method without a body has its whole header: the line behind an annotation and parameters over
/// several lines.
#[test]
fn a_method_without_a_body_shows_its_parameters() -> TestResult {
    let root = support::exclusive_dir("receiver-bodyless")?;
    let cases = [
        (
            "A.java",
            "interface A {\n  @Can(\"(\")\n  Row pick(\n      int count,\n      Row row);\n}\n",
            "@Can(\"(\") Row pick(int count, Row row)",
        ),
        (
            "A.cs",
            "interface A {\n  [Can]\n  Row pick(\n      int count,\n      Row row);\n}\n",
            "[Can] Row pick(int count, Row row)",
        ),
        (
            "A.kt",
            "interface A {\n  @Can\n  fun pick(\n      count: Int,\n      row: Row): Row\n}\n",
            "@Can fun pick(count: Int, row: Row): Row",
        ),
        (
            "A.groovy",
            "interface A {\n  @Can\n  Row pick(\n      int count,\n      Row row)\n}\n",
            "@Can Row pick(int count, Row row)",
        ),
        (
            "A.scala",
            "trait A {\n  @can\n  def pick(\n      count: Int,\n      row: Row): Row\n}\n",
            "@can def pick(count: Int, row: Row): Row",
        ),
        (
            "A.swift",
            "protocol A {\n  @can\n  func pick(\n      count: Int,\n      row: Row) -> Row\n}\n",
            "@can func pick(count: Int, row: Row) -> Row",
        ),
        (
            "a.dart",
            "abstract class A {\n  Row pick(\n      int count,\n      Row row);\n}\n",
            "Row pick(int count, Row row)",
        ),
        (
            "A.php",
            "<?php\ninterface A {\n  #[Can]\n  public function pick(\n      int $count,\n      Row $row): Row;\n}\n",
            "#[Can] public function pick(int $count, Row $row): Row",
        ),
        (
            "a.d.ts",
            "export interface A {\n  pick(\n    count: number,\n    row: Row): Row;\n}\n",
            "pick(count: number, row: Row): Row",
        ),
        (
            "a.rs",
            "pub trait A {\n  fn pick(\n      count: i32,\n      row: Row) -> Row;\n}\n",
            "fn pick(count: i32, row: Row) -> Row",
        ),
        (
            "a.hpp",
            "class A {\n public:\n  virtual Row pick(\n      int count,\n      Row row) = 0;\n};\n",
            "virtual Row pick(int count, Row row) = 0",
        ),
    ];
    for (file, source, signature) in cases {
        let tree = root.join(file.replace('.', "-"));
        write(&tree, &[(file, source)])?;
        let output = support::command(BINARY, &root)
            .args(["show", "pick", "-C"])
            .arg(&tree)
            .output()?;
        let answer = String::from_utf8(output.stdout)?;
        assert_eq!(answer.lines().nth(1), Some(signature), "{file}: {answer}");
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// `bind(Row.class).to(..)`: the overload that the arguments choose has the result.
#[test]
fn a_chain_goes_on_from_the_overload_that_was_called() -> TestResult {
    let root = support::exclusive_dir("receiver-chained-overload")?;
    write(
        &root,
        &[
            (
                "Own.java",
                "class Key {}\ninterface Plain {\n  Plain to(Class<?> c);\n}\ninterface Named {\n  Plain with(Class<?> c);\n  Plain to(Class<?> c);\n}\nabstract class Mod {\n  Plain bind(Key k) { return null; }\n  Named bind(Class<?> c) { return null; }\n}\nclass Own extends Mod {\n  void byClass() { bind(Own.class).to(Own.class); }\n  void byKey() { bind(new Key()).to(Own.class); }\n  void twice() { bind(Own.class).with(Own.class)\n      .to(Own.class); }\n}\n",
            ),
            (
                "Own.cs",
                "class Slow { public void Run() {} }\nclass Fast { public void Run() {} }\nclass Pick {\n  public Slow Of(int n) { return null; }\n  public Fast Of(string s) { return null; }\n  void Numbers() { Of(1).Run(); }\n  void Words() { Of(\"a\").Run(); }\n}\n",
            ),
        ],
    )?;
    let (plain, named) = ("to Own.java:3", "to Own.java:7");
    assert_members(&root, "byClass", &[named], &[plain])?;
    assert_members(&root, "byKey", &[plain], &[named])?;
    assert_members(&root, "twice", &["with Own.java:6", plain], &[named])?;
    assert_members(&root, "Numbers", &["Run Own.cs:1"], &["Run Own.cs:2"])?;
    assert_members(&root, "Words", &["Run Own.cs:2"], &["Run Own.cs:1"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// The arguments choose the overload: conditions, operators, elements, boxed numbers, results of
/// the platform, annotations of a static import and arrays; in C# also names, type arguments and
/// the parameters of a lambda. An argument of unknown type leaves all of them.
#[test]
fn arguments_choose_the_overload() -> TestResult {
    let root = support::exclusive_dir("receiver-argument-types")?;
    write(
        &root,
        &[
            (
                "Names.java",
                "package j;\nimport java.lang.annotation.Annotation;\n@interface Named { String value(); }\nclass Names { static Named named(String text) { return null; } }\nclass Row { long id; int size() { return 1; } void shut() {} String shut(int a) { return \"\"; } }\nclass Log implements java.io.Closeable { public void close() {} }\nclass Out {\n  void put(String a) {}\n  void put(boolean a) {}\n  void put(long a) {}\n  void put(double a) {}\n  void put(Number a) {}\n  void put(Class<?> a) {}\n  void put(Row a) {}\n  void tag(Class<?> a) {}\n  void tag(Annotation a) {}\n  void all(Row... rows) {}\n  void all(Iterable<Row> rows) {}\n  void any(Object a) {}\n  void any(Row a) {}\n  void read(java.io.Reader a, Class<?> b) {}\n  void read(Log a, java.lang.reflect.Type b) {}\n  void from(Source<Row> a) {}\n  void from(lib.Source<Row> a) {}\n}\ninterface Source<T> extends lib.Source<T> {}\n",
            ),
            (
                "Use.java",
                "package j;\nimport static j.Names.named;\nclass Use {\n  int[] rows;\n  void text(Out o, Row r, String s) { o.put(r == null ? null : s); o.put('\"' + s + '\"'); }\n  void flag(Out o, Row r) { o.put(r != null && r.size() > 1); }\n  void number(Out o, Row r) { o.put(r.size() + 1); o.put(-r.id); }\n  void small(Out o) { o.put(2.5E-3); }\n  void boxed(Out o, Integer i, int n) { o.put(Integer.valueOf(n)); o.put(i); }\n  void unboxed(Out o, Number n) { o.put(n.longValue()); }\n  void element(Out o, Row[] held, Class<?>[] types) { o.put(held[0]); o.put(types[0]); }\n  void field(Out o) { o.put(rows[0]); }\n  void marked(Out o) { o.tag(named(\"x\")); o.tag(Names.named(\"y\")); }\n  void list(Out o, Iterable<Row> rows) { o.all(rows); }\n  void array(Out o, Row... rows) { o.all(rows); }\n  void nothing(Out o) { o.any(null); }\n  void open(Out o, Log log) { o.read(log, Row.class); }\n  void result(Out o, Row r) { o.put(r.shut(1)); }\n  void source(Out o, Source<Row> s) { o.from(s); }\n  void lambda(Out o) { o.from(() -> null); }\n  void unknown(Out o, Other x) { o.put(x.y()); }\n}\n",
            ),
            (
                "Outside.java",
                "package j;\nimport lib.Source;\nclass Outside {\n  void foreign(Out o, Source<Row> s) { o.from(s); }\n}\n",
            ),
            (
                "Own.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace C;\npublic class Leaf : Node {}\npublic class Twig : Node { public Node Up; }\npublic class Node {}\npublic class Sink { public Sink(Func<int, int> f) {} }\npublic class Out {\n  public void To(Sink s, int level = 1) {}\n  public void To<T>(int level) {}\n  public void To<A, B>(int level) {}\n  public void To(Twig a, int level) {}\n  public void Say(string s) {}\n  public void Say(string s, params object?[]? rest) {}\n  public void Say<T>(string s, T one) {}\n  public void Run(Action<int> a) {}\n  public void Run(Action<int, int> a) {}\n  public void Set(int size = 1, string name = \"\") {}\n  public void Set(int size = 1, Node? node = null) {}\n  public void Pairs(IEnumerable<int> a) {}\n  void Pairs(IReadOnlyDictionary<int, int> a) {}\n}\npublic abstract class Base {\n  protected virtual int Go(Node n) { return 0; }\n  protected abstract int Go(Leaf n);\n  protected abstract int Go(Twig n);\n}\npublic class Own : Base {\n  protected override int Go(Leaf n) { return 1; }\n  protected override int Go(Twig n) { return 1; }\n  int Upper(Twig n) { return Go(n.Up); }\n  int Leafed(Leaf n) { return Go(n); }\n  void Lambda(Out o) { o.To(new Sink(a => a + 1)); }\n  void Marks(Out o) { o.Say(\"is it? yes!\"); }\n  void Typed(Out o) { o.To<int>(1); }\n  void Pair(Out o) { o.To<int, int>(1); }\n  void Many(Out o, object?[]? rest) { o.Say(\"a\", rest); }\n  void One<T>(Out o, T value) { o.Say(\"a\", value); }\n  void Two(Out o) { o.Run((a, b) => { }); }\n  void Named(Out o, Node x) { o.Set(node: x); }\n  void Made(Out o) { var t = Make(); o.To(t, 2); }\n  Twig Make() { return new Twig(); }\n  void Private(Out o, Dictionary<int, int> d) { o.Pairs(d); }\n  void Unknown(Out o, Other x) { o.Say(\"a\", x.Y); }\n}\n",
            ),
            (
                "Join.groovy",
                "class Paper {\n  void put(String a) {}\n  void put(int a) {}\n}\nclass Join {\n  void join(Paper o, int n) { o.put(n + 'x') }\n  void sum(Paper o, int n) { o.put(n + 1) }\n}\n",
            ),
        ],
    )?;
    let java = [
        ("text", "put", 8),
        ("flag", "put", 9),
        ("number", "put", 10),
        ("small", "put", 11),
        ("boxed", "put", 12),
        ("unboxed", "put", 10),
        ("field", "put", 10),
        ("marked", "tag", 16),
        ("list", "all", 18),
        ("array", "all", 17),
        ("nothing", "any", 20),
        ("open", "read", 22),
        ("result", "put", 8),
        ("source", "from", 23),
        ("lambda", "from", 23),
    ];
    let csharp = [
        ("Upper", "Go", 24),
        ("Leafed", "Go", 29),
        ("Lambda", "To", 9),
        ("Marks", "Say", 13),
        ("Typed", "To", 10),
        ("Pair", "To", 11),
        ("Many", "Say", 14),
        ("One", "Say", 15),
        ("Two", "Run", 17),
        ("Named", "Set", 19),
        ("Made", "To", 12),
        ("Private", "Pairs", 20),
    ];
    let cases = java
        .map(|case| ("Names.java", "Use", case))
        .into_iter()
        .chain(csharp.map(|case| ("Own.cs", "Own", case)));
    for (file, class, (caller, method, line)) in cases {
        let mut found = targets(&root, &format!("{class}.{caller}"))?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        assert_eq!(found, [format!("{method} {file}:{line}")], "{caller}");
    }
    assert_members(
        &root,
        "Use.element",
        &["put Names.java:13", "put Names.java:14"],
        &["put Names.java:8", "put Names.java:10"],
    )?;
    assert_members(
        &root,
        "Outside.foreign",
        &["from Names.java:24"],
        &["from Names.java:23"],
    )?;
    assert_members(
        &root,
        "Use.unknown",
        &["put Names.java:8", "put Names.java:14"],
        &[],
    )?;
    assert_members(
        &root,
        "Own.Unknown",
        // `T` becomes the type of the argument; the list runs only if that is `object`.
        &["Say Own.cs:15?"],
        &["Say Own.cs:13", "Say Own.cs:14"],
    )?;
    // In Groovy `'x'` is a string, so `n + 'x'` is no number.
    let (text, number) = ("put Join.groovy:2", "put Join.groovy:3");
    assert_members(&root, "Join.join", &[text], &[])?;
    assert_members(&root, "Join.sum", &[number], &[text])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// C#: what no argument tells leaves a generic method out, a value becomes no delegate, the type of
/// the receiver picks the extension, a method of the type comes before every extension, and a class
/// whose methods take none of the arguments is not meant.
#[test]
fn csharp_calls_leave_out_what_the_language_forbids() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-forbidden")?;
    write(
        &root,
        &[
            (
                "Out.cs",
                "using System;\nnamespace C;\npublic enum Level { Low, High }\npublic class Switch {}\npublic interface ILog { void Go(string a); }\npublic class Log : ILog { public void Go(string a) {} }\npublic class List<K, T> {}\npublic class Text<T> {}\npublic class Out {\n  public void Sink(ILog log) {}\n  public void Sink<S>(Level level = Level.Low) where S : ILog, new() {}\n  public void Map(string key, Action<string, Out> run) {}\n  public void Map<K>(string key, Action<K, Out> run) {}\n  public void Lead(Action<Out> run) {}\n  public void Lead(ILog log) {}\n  public void Set(string a, Level b) {}\n  public void Set(string a, Switch b) {}\n  public void Tell(string a, params object?[]? rest) {}\n  public void Tell<T>(string a, T one) {}\n  public void Tell<T, U>(string a, T one, U two) {}\n  public Out With(string name, object value) { return this; }\n  [Obsolete(\"See Take(a, b)\")]\n  public void Take([NotNull] out Level a) {}\n  public void Take([NotNull] out Level a, out int b) {}\n  public Level Lev(ILog log) { return 0; }\n  public Level Lev(ILog log, Level level) { return 0; }\n  public void Fill(object a) {}\n  public void Fill<T>(T a) {}\n  public void Fill(ReadOnlySpan<object?> a) {}\n  public Span<object?> Cut() { return default; }\n  [OverloadResolutionPriority(2)]\n  public void Push(params ReadOnlySpan<ILog> logs) {}\n  [OverloadResolutionPriority(1)]\n  public void Push(params IEnumerable<ILog> logs) {}\n  public void Push(params ILog[] logs) {}\n  public void Long(ILog a, int b, int c, int d, int e, int f, int g, int h, int i, string j) {}\n  public void Long(ILog a, int b, int c, int d, int e, int f, int g, int h, int i, Level j) {}\n}\npublic static class Adds {\n  public static Out With<V>(this Out self, Level level, string name, V value) { return self; }\n  public static Out With<V>(this Out self, string name, V value) { return self; }\n  public static List<K, U> Value<K, T, U>(this List<K, T> self, U value) { return null; }\n  public static Text<U> Value<T, U>(this Text<T> self, U value) { return null; }\n  public static void Add(this ILog self, Log one = null) {}\n}\npublic static class More {\n  public static void Add(this Out self, Action<int, Out> run) {}\n}\npublic static class Make { public static List<K, T> Same<K, T>(K one) { return null; } }\n",
            ),
            (
                "Use.cs",
                "using System;\nusing A.Model;\nusing C;\nusing static C.Level;\nnamespace U;\npublic class Use {\n  void Sinks(Out o, dynamic x) { o.Sink(x.Y); }\n  void Maps(Out o) { o.Map(\"a\", (k, p) => { }); }\n  void Leads(Out o, Log log) { o.Lead(log); }\n  void Sets(Out o) { o.Set(\"a\", High); }\n  void Tells(Out o, Other x) { o.Tell(\"a\", x.Y, x.Z); }\n  void Lists(Out o, object[] rest) { o.Tell(\"a\", rest); }\n  void Withs(Out o, Other x) { o.With(\"a\", x.Y); }\n  void Values(Other x) { Make.Same(x.Y).Value(1); }\n  void Adds(Other x) { x.Out.Add((a, b) => { }); }\n  void Lines(Out o, IEnumerable<Log> logs) { o.Push(logs); }\n  void Ones(Out o, Log log) { o.Push(log, log); }\n  void Longs(Out o, Log log) { o.Long(log, 1, 1, 1, 1, 1, 1, 1, 1, \"a\"); }\n  void Outs(Out o, Log log) { o.Lev(log); }\n  void Takes(Out o) { o.Take(out var a, out var b); }\n  void Fills(Out o) { var cut = o.Cut(); o.Fill(cut); }\n  void Chains(Other x) { Make.Same(x.Y).Value(1).Value(2); }\n}\n",
            ),
        ],
    )?;
    // The type with parameters stands in a namespace that comes first.
    write(
        &root,
        &[(
            "Model.cs",
            "namespace A.Model;\npublic struct Make<T> { public T Kind; }\n",
        )],
    )?;
    for (caller, method, expected) in [
        ("Sinks", "Sink", "Sink Out.cs:10"),
        ("Maps", "Map", "Map Out.cs:12"),
        ("Leads", "Lead", "Lead Out.cs:15"),
        ("Sets", "Set", "Set Out.cs:16"),
        ("Tells", "Tell", "Tell Out.cs:20?"),
        ("Lists", "Tell", "Tell Out.cs:18"),
        ("Withs", "With", "With Out.cs:21"),
        ("Values", "Value", "Value Out.cs:42"),
        ("Adds", "Add", "Add Out.cs:47?"),
        ("Takes", "Take", "Take Out.cs:24"),
        ("Outs", "Lev", "Lev Out.cs:25"),
        ("Lines", "Push", "Push Out.cs:33"),
        ("Ones", "Push", "Push Out.cs:31"),
        ("Longs", "Long", "Long Out.cs:36"),
        ("Fills", "Fill", "Fill Out.cs:29"),
        ("Chains", "Value", "Value Out.cs:42"),
        ("Chains", "Same", "Same Out.cs:49"),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Java: the arguments of a type lead through lists, maps, chains, lambdas and `Class<T>` to the
/// method that runs; a list without arguments leads nowhere.
#[test]
fn java_type_arguments_lead_to_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-java-generics")?;
    write(
        &root,
        &[
            (
                "Row.java",
                "package j;\nimport java.util.*;\nclass Row { void go() {} List<Cell> cells() { return null; } Map<String, Cell> named; Box<Cell> box() { return null; } }\nclass Cell { void go() {} Row up() { return null; } }\nclass Other { void go() {} Other up() { return null; } }\nclass Base<T> { T first; T one() { return null; } }\nclass Box<E> extends Base<E> { void each(Visitor<E> visitor) {} E take(Class<? extends E> kind) { return null; } }\ninterface Visitor<V> { void visit(int place, V value); default void end() {} }\ninterface Maker { <T> T make(Class<T> kind); <T> Box<T> boxed(Class<T> kind); static <A> A same(A value) { return value; } }\n",
            ),
            (
                "Use.java",
                "package j;\nimport java.util.*;\nclass Use {\n  Map<String, List<Row>> all;\n  void index(List<Row> rows) { rows.get(0).go(); }\n  void nested() { all.get(\"a\").get(0).go(); }\n  void entry() { for (Map.Entry<String, List<Row>> e : all.entrySet()) e.getValue().get(1).go(); }\n  void field(Row row) { row.named.get(\"a\").go(); }\n  void chain(Row row) { row.cells().get(0).up().go(); }\n  void lambda(List<Row> rows) { rows.forEach(r -> r.go()); }\n  void stream(List<Row> rows) { rows.stream().filter(r -> r != null).findFirst().get().go(); }\n  void inner(List<Row> rows) { rows.forEach(r -> r.cells().forEach(c -> { c.go(); })); }\n  void kind(Maker maker) { maker.make(Cell.class).go(); }\n  void boxed(Maker maker) { maker.boxed(Row.class).one().go(); }\n  void above(Row row) { row.box().one().go(); row.box().first.go(); }\n  void visits(Row row) { row.box().each((at, c) -> c.go()); }\n  void plain(List rows, List<?> some) { rows.get(0).go(); some.get(0).go(); }\n  void typed(Row[] rows) { rows[0].cells().get(0).go(); }\n  void given(List<Cell> cells) { Maker.same(cells.get(0)).go(); }\n}\n",
            ),
        ],
    )?;
    let (row, cell) = ("go Row.java:3?", "go Row.java:4?");
    for (caller, expected) in [
        ("index", &[row][..]),
        ("nested", &[row]),
        ("entry", &[row]),
        ("field", &[cell]),
        ("chain", &[row]),
        ("lambda", &[row]),
        ("stream", &[row]),
        ("inner", &[cell]),
        ("kind", &[cell]),
        ("boxed", &[row]),
        ("above", &[cell]),
        ("visits", &[cell]),
        ("plain", &[]),
        ("typed", &[cell]),
        ("given", &[cell]),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with("go "));
        found.dedup();
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C#: the same through LINQ, dictionaries, delegates and `Get<Row>()`.
#[test]
fn csharp_type_arguments_lead_to_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-generics")?;
    write(
        &root,
        &[
            (
                "Row.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace C;\npublic class Row { public void Go() {} public IReadOnlyList<Cell> Cells { get; } public Dictionary<string, Cell> Named; }\npublic class Cell { public void Go() {} public Row Up() { return null; } }\npublic class Other { public void Go() {} public Other Up() { return null; } }\npublic class Base<T> { public T First; public T One() { return default; } }\npublic class Box<E> : Base<E> { public void Each(Action<int, E> visit) {} public void Pick(Chooser<E> choose) {} }\npublic delegate bool Chooser<V>(V value, int place);\npublic static class Adds { public static void All<T>(this IEnumerable<T> list, Action<T> run) {} public static T Only<T>(this Box<T> box) { return default; } }\n",
            ),
            (
                "Use.cs",
                "using System;\nusing System.Collections.Generic;\nusing System.Linq;\nnamespace C;\npublic class Use {\n  Dictionary<string, List<Row>> all;\n  void Index(List<Row> rows) { rows[0].Go(); }\n  void Nested() { all[\"a\"].First().Go(); }\n  void Pair() { foreach (var e in all) { e.Value[1].Go(); } }\n  void Field(Row row) { row.Named[\"a\"].Go(); }\n  void Chain(Row row) { row.Cells.First().Up().Go(); }\n  void Lambda(List<Row> rows) { rows.ForEach(r => r.Go()); }\n  void Linq(List<Row> rows) { rows.Where(r => r != null).SelectMany(r => r.Cells).Any(); rows.OrderBy(r => 1).First().Go(); }\n  void Inner(List<Row> rows) { rows.ForEach(r => r.Cells.ToList().ForEach(c => { c.Go(); })); }\n  void Own(List<Row> rows) { rows.All(r => r.Go()); }\n  void Above(Box<Cell> box) { box.One().Go(); box.First.Go(); }\n  void Visits(Box<Cell> box) { box.Each((at, c) => c.Go()); }\n  void Picks(Box<Cell> box) { box.Pick((c, at) => { c.Go(); return true; }); }\n  void Extended(Box<Cell> box) { box.Only().Go(); }\n  void Kinds(List<object> all) { all.OfType<Cell>().First().Go(); }\n  void Plain(List<object> rows) { rows[0].Go(); }\n  void Local(Row row) { var cell = row.Cells.Last(); cell.Go(); }\n}\n",
            ),
        ],
    )?;
    let (row, cell) = ("Go Row.cs:4?", "Go Row.cs:5?");
    for (caller, expected) in [
        ("Index", &[row][..]),
        ("Nested", &[row]),
        ("Pair", &[row]),
        ("Field", &[cell]),
        ("Chain", &[row]),
        ("Lambda", &[row]),
        ("Linq", &[row]),
        ("Inner", &[cell]),
        ("Own", &[row]),
        ("Above", &[cell]),
        ("Visits", &[cell]),
        ("Picks", &[cell]),
        ("Extended", &[cell]),
        ("Kinds", &[cell]),
        ("Plain", &[]),
        ("Local", &[cell]),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with("Go "));
        found.dedup();
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Java: `Outer.this`, a class body behind `new` and the methods that an anonymous class inherits.
#[test]
fn java_classes_around_and_behind_new() -> TestResult {
    let root = support::exclusive_dir("receiver-java-around")?;
    write(
        &root,
        &[
            (
                "Row.java",
                "package j;\nclass Row { void go() {} }\nclass Other { void go() {} }\nclass Lit<T> { void kind() {} }\nclass Lot<T> { void kind() {} }\ninterface Source<T> { T get(); }\nclass Binder { void to(Source<?> p) {}\n void to(Class<?> c) {}\n void to(String s) {} }\nabstract class Module { <T> Source<T> source(Class<T> c) { return null; } abstract void configure(); Binder bind() { return null; } }\n",
            ),
            (
                "Use.java",
                "package j;\nimport java.util.List;\nabstract class Use<K> {\n  Object map = new Object() { void run(K key) { Use.this.create(key).go(); } };\n  Row create(K key) { return null; }\n  void lit() { new Lit<List<String>>() {}.kind(); }\n  Module module() { return new Module() { void configure() { bind().to(source(String.class)); } }; }\n}\n",
            ),
        ],
    )?;
    for (caller, method, expected) in [
        ("Use.run", "go", &["go Row.java:2?"][..]),
        ("Use.lit", "kind", &["kind Row.java:4?"]),
        ("Use.module.configure", "to", &["to Row.java:7"]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C#: tuples, qualified types, `using`, delegates that are called, extensions by the type of the
/// receiver, `[a, b]`, a method as an argument and a method with the name of a platform type.
#[test]
fn csharp_values_of_every_form_lead_to_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-forms")?;
    write(
        &root,
        &[
            (
                "Row.cs",
                "namespace A.B;\npublic class Row { public void Go() {} public Row Same() { return this; } }\n",
            ),
            (
                "Other.cs",
                "namespace D;\npublic class Row { public void Go() {} public Row Same() { return this; } }\n",
            ),
            (
                "Use.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace C;\npublic delegate A.B.Row Parse(string text);\npublic class Use {\n  private global::A.B.Row one_;\n  Dictionary<string, A.B.Row> all;\n  Use(Func<A.B.Row, int> take) {}\n  Use() {}\n  (global::A.B.Row, Use) Two() { return (null, null); }\n  A.B.Row Get() { return null; }\n  void Field() { one_.Go(); }\n  void Parts() { var (a, b) = Two(); a.Go(); }\n  void Item() { Two().Item1.Go(); }\n  void Pairs() { foreach (var (name, row) in all) { row.Go(); } }\n  void Block() { using (var a = Get()) { a.Go(); } }\n  void Called(Parse parse, Func<int, A.B.Row> make) { parse(\"a\").Go(); make(1).Go(); }\n  void Made() { new Use(row => { row.Go(); return 1; }); }\n}\n",
            ),
            (
                "Take.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace C;\npublic static class LogAdds { public static ILoggingBuilder AddIt(this ILoggingBuilder to, bool own = false) { return to; } }\npublic static class StoreAdds { public static IServiceCollection AddIt(this IServiceCollection to, bool own = false) { return to; } }\npublic class Take {\n  static void List(string a, params object[] rest) {}\n  static void List<T>(string a, T one) {}\n  static void Each(System.IO.TextWriter to) {}\n  static void Each(Action<string> to) {}\n  static string String() { return \"\"; }\n  void Items(int x) { List(\"a\", [x, x]); }\n  void One(int x) { List(\"a\", x); }\n  void Group() { var list = new List<string>(); Each(list.Add); }\n  void Own() { String(); }\n  void Services() { new ServiceCollection().AddLogging(to => { to.AddIt(); }); }\n  void Store() { var to = new ServiceCollection(); to.AddIt(); }\n}\n",
            ),
        ],
    )?;
    let row = "Go Row.cs:2";
    let guess = "Go Row.cs:2?";
    for (caller, method, expected) in [
        ("Use.Field", "Go", &[row][..]),
        ("Use.Parts", "Go", &[guess]),
        ("Use.Item", "Go", &[guess]),
        ("Use.Pairs", "Go", &[guess]),
        ("Use.Block", "Go", &[guess]),
        ("Use.Called", "Go", &[guess]),
        ("Use.Made", "Go", &[guess]),
        ("Take.Items", "List", &["List Take.cs:7"]),
        ("Take.One", "List", &["List Take.cs:8"]),
        ("Take.Group", "Each", &["Each Take.cs:10"]),
        ("Take.Own", "String", &["String Take.cs:11"]),
        ("Take.Services", "AddIt", &["AddIt Take.cs:4"]),
        ("Take.Store", "AddIt", &["AddIt Take.cs:5"]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        found.dedup();
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C#: `Wrap<Out>` and `Wrap` are two classes; the written type arguments choose one, a bare name
/// that the source does not explain names both, inferred.
#[test]
fn csharp_classes_differ_by_their_type_parameters() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-arity")?;
    write(
        &root,
        &[(
            "Use.cs",
            "using System;\nusing System.Collections.Generic;\nnamespace C;\npublic class In {}\npublic class Out {}\npublic interface IHandler<TIn, TOut> { TOut Handle(TIn a); }\npublic interface IHandler<TIn> { void Handle(TIn a); }\npublic abstract class Base { public abstract void Run(object a); }\npublic abstract class Wrap<T> : Base { public abstract T Handle(In a, int b); }\npublic abstract class Wrap : Base { public abstract void Handle(In a, int b); }\npublic class Use {\n  Dictionary<Type, Base> all;\n  void Two(IServiceProvider p) { p.GetRequiredService<IHandler<In, Out>>().Handle((In) null); }\n  void One(IServiceProvider p) { p.GetRequiredService<IHandler<In>>().Handle((In) null); }\n  void Cast() { var h = (Wrap<Out>)all[typeof(In)]; h.Handle(null, 1); }\n  void As() { var h = all[typeof(In)] as Wrap<Out>; h.Handle(null, 1); }\n  void Plain() { var h = (Wrap)all[typeof(In)]; h.Handle(null, 1); }\n}\n",
        )],
    )?;
    for (caller, expected) in [
        ("Two", "Handle Use.cs:6?"),
        ("One", "Handle Use.cs:7?"),
        ("Cast", "Handle Use.cs:9"),
        ("As", "Handle Use.cs:9"),
        ("Plain", "Handle Use.cs:10?"),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with("Handle "));
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: type arguments lead through collections, futures, closures, function types and the
/// parameters of a class to the method that runs.
#[test]
fn dart_type_arguments_lead_to_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-generics")?;
    write(
        &root,
        &[
            (
                "lib/row.dart",
                "class Row {\n  Row same() => this;\n  void go() {}\n}\nclass Other {\n  Other same() => this;\n  void go() {}\n  Other get body => this;\n  Other load() => this;\n}\nclass Holder<T extends Object> {\n  final T _it;\n  Holder(this._it);\n}\nclass Reply {\n  Page page() => Page();\n  Page get body => Page();\n}\nclass Page {\n  Future<Row> load() async => Row();\n}\nclass Button {\n  final void Function(Row) onTap;\n  final List<Row> items;\n  const Button({required this.onTap, required this.items});\n}\ntypedef Handler<T> = Future<T> Function(Row row, int n);\nextension More on Row {\n  void extra() {}\n}\nclass Coding {\n  const Coding._();\n  Row get row => Row();\n}\nconst coding = Coding._();\nFuture<Reply> send() async => Reply();\nFuture<T> each<T>(Future<T> Function(Row) run) async => run(Row());\nvoid take(Handler<Reply> handler) {}\n",
            ),
            (
                "lib/use.dart",
                "import 'row.dart';\nclass Task extends Holder<Row> {\n  Task(super.it);\n  void field() { _it.go(); }\n}\nclass Shop {\n  final _all = <Row>{};\n  void literal() { for (final row in _all) { row.go(); } }\n}\nvoid closure() { each((row) async { row.go(); return row; }); }\nFuture<void> waited() async { final reply = await send(); final row = await reply.body.load(); row.go(); }\nFuture<void> grouped() async { final row = await (await send()).page().load(); row.go(); }\nvoid after() { send().then((reply) => reply.body.load()); }\nvoid maps(Map<String, List<Row>> all) { for (final e in all.entries) { e.value.first.go(); } }\nvoid pairs(Map<String, List<Row>> all) { all.forEach((name, rows) => rows.last.go()); }\nvoid named() { Button(items: [], onTap: (row) { row.go(); }); }\nvoid alias() { take((row, n) async { row.go(); return Reply(); }); }\nvoid extended(List<Row> all) { all.first.extra(); }\nvoid global() { coding.row.go(); }\nvoid open(dynamic all) { for (final one in all) { one.go(); } }\n",
            ),
        ],
    )?;
    let go = "go lib/row.dart:3?";
    for (caller, method, expected) in [
        ("Task.field", "go", &[go][..]),
        ("Shop.literal", "go", &[go]),
        ("closure", "go", &[go]),
        ("waited", "go", &[go]),
        ("grouped", "go", &[go]),
        ("after", "load", &["load lib/row.dart:20?"]),
        ("maps", "go", &[go]),
        ("pairs", "go", &[go]),
        ("named", "go", &[go]),
        ("alias", "go", &[go]),
        ("extended", "extra", &["extra lib/row.dart:29?"]),
        ("global", "go", &[go]),
        ("open", "go", &[]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        found.dedup();
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: a member without its type behind `return` of an optional result and in `a ? .b : .c`,
/// and calls in computed properties of an extension, also of a type from another module.
#[test]
fn swift_members_follow_results_choices_and_extensions() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-places")?;
    write(
        &root,
        &[
            (
                "Package.swift",
                "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(name: \"P\", targets: [.target(name: \"Kit\"), .target(name: \"App\", dependencies: [\"Kit\"])])\n",
            ),
            (
                "Sources/Kit/Kit.swift",
                "public struct Info { public var id: Int }\n",
            ),
            (
                "Sources/App/Name.swift",
                "enum Name { case long(String); case short(Character) }\nenum Other { case long(String); case short(Character) }\nstruct Use {\n  var held: Name\n  func maybe() -> Name? { return .long(\"a\") }\n  func chosen(b: Bool) -> Name? { return b ? .long(\"a\") : nil }\n  func take(_ n: Name, by: Name?) {}\n  func given(b: Int) { take(b == 1 ? .long(\"a\") : .long(\"b\"), by: nil) }\n  func labeled(b: Bool) { take(held, by: b ? .long(\"a\") : nil) }\n  mutating func assigned(b: Bool) { held = b ? .long(\"a\") : held }\n  func number() -> Int? { return .long(\"a\") }\n}\n",
            ),
            (
                "Sources/App/Info.swift",
                "import Kit\nextension Info {\n  private func spec(_ a: Int) -> Int { a }\n  var one: Int { spec(1) }\n  var two: Int { self.spec(2) }\n}\nstruct Loud {\n  func spec(_ a: Int) -> Int { a }\n}\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("Use.maybe", &["long Sources/App/Name.swift:1"][..]),
        ("Use.chosen", &["long Sources/App/Name.swift:1"]),
        ("Use.given", &["long Sources/App/Name.swift:1?"]),
        ("Use.labeled", &["long Sources/App/Name.swift:1?"]),
        ("Use.assigned", &["long Sources/App/Name.swift:1"]),
        ("Use.number", &[]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with("long "));
        assert_eq!(found, expected, "{caller}");
    }
    let output = support::command(BINARY, &root)
        .args(["show", "Info.spec", "Loud.spec", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    let callers: Vec<&str> = text.lines().filter(|line| line.starts_with("< ")).collect();
    assert_eq!(callers, ["< Sources/App/Info.swift:4,5"], "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C#: where no method of the class takes the arguments, its extension runs; a lambda names no
/// type parameter; plain values tell overloads apart.
#[test]
fn csharp_extensions_run_where_no_method_fits() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-beside")?;
    write(
        &root,
        &[(
            "Use.cs",
            "using System;\nnamespace C;\npublic class Cfg {\n  public Cfg When(Func<int, bool> test, Action<Cfg> run) { return this; }\n  public Cfg Only(Func<int, bool> test) { return this; }\n  public Cfg Map(string key, Action<string, Cfg> run, int limit = 0) { return this; }\n  public Cfg Map<K>(string key, Action<K, Cfg> run, int limit = 0) { return this; }\n  public void Take(Type a) {}\n  public void Take(string a) {}\n  public void Take(int a) {}\n}\npublic static class Adds {\n  public static Cfg When(this Cfg to, string test, Action<Cfg> run) { return to; }\n  public static Cfg Only(this Loud to, string test) { return null; }\n}\npublic class Loud {}\npublic class Use {\n  void Text(Cfg c) { c.When(\"a\", x => {}); }\n  void Code(Cfg c) { c.When(a => a > 1, x => {}); }\n  void Other(Cfg c) { c.Only(\"a\"); }\n  void Open(Cfg c) { c.Map(\"a\", (_, _) => {}, limit: 1); }\n  void Kind(Cfg c) { var a = typeof(Use); c.Take(a); }\n  void Word(Cfg c) { var a = \"b\"; c.Take(a); }\n  void Count(Cfg c) { var a = 5; c.Take(a); }\n}\n",
        )],
    )?;
    for (caller, method, expected) in [
        ("Text", "When", "When Use.cs:13"),
        ("Code", "When", "When Use.cs:4"),
        ("Other", "Only", "Only Use.cs:5"),
        ("Open", "Map", "Map Use.cs:6"),
        ("Kind", "Take", "Take Use.cs:8"),
        ("Word", "Take", "Take Use.cs:9"),
        ("Count", "Take", "Take Use.cs:10"),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        let found: Vec<&str> = found.iter().map(|it| it.trim_end_matches('?')).collect();
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Java: the components of a record are its fields and accessors, reflection gives names and
/// annotations.
#[test]
fn java_records_and_reflection_choose_overloads() -> TestResult {
    let root = support::exclusive_dir("receiver-java-records")?;
    write(
        &root,
        &[(
            "Use.java",
            "package j;\nimport java.lang.annotation.Annotation;\nrecord Row(int id, String name) {}\nclass Out {\n  void put(int a) {}\n  void put(String a) {}\n  void put(Annotation a) {}\n  void put(Class<?> a) {}\n}\nclass Use {\n  void field(Out o, Row r) { o.put(r.id + 6); }\n  void accessor(Out o, Row r) { o.put(r.name()); }\n  void name(Out o) { o.put(Use.class.getName()); }\n  void mark(Out o) { o.put(Use.class.getDeclaredField(\"a\").getDeclaredAnnotations()[0]); }\n  void kind(Out o) { o.put(Use.class); }\n}\n",
        )],
    )?;
    for (caller, line) in [
        ("field", 5),
        ("accessor", 6),
        ("name", 6),
        ("mark", 7),
        ("kind", 8),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with("put "));
        assert_eq!(found, [format!("put Use.java:{line}")], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C++: a declaration goes with the definition that takes the same types, and a call through the
/// base runs that one.
#[test]
fn cpp_overloads_pair_by_their_parameter_types() -> TestResult {
    let root = support::exclusive_dir("receiver-cpp-pairs")?;
    write(
        &root,
        &[
            (
                "cmp.h",
                "class Slice {};\nclass Key {};\nclass Base {\n public:\n  virtual int Compare(const Slice& a, const Slice& b) const = 0;\n};\nclass Sub : public Base {\n public:\n  int Compare(const Slice& a, const Slice& b) const override;\n  int Compare(const Key& a, const Key& b) const;\n};\ninline int Sub::Compare(const Key& a, const Key& b) const { return 0; }\n",
            ),
            (
                "cmp.cc",
                "#include \"cmp.h\"\nint Sub::Compare(const Slice& a, const Slice& b) const { return 1; }\nint run(const Base* base, const Slice& a) { return base->Compare(a, a); }\n",
            ),
        ],
    )?;
    let mut found = targets(&root, "run")?;
    found.retain(|target| target.contains("::Compare "));
    found.sort();
    assert_eq!(found, ["Base::Compare cmp.h:5", "Sub::Compare cmp.cc:2?"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a class that other files open around a nested class is the part with its methods.
#[test]
fn ruby_reopened_classes_are_the_part_with_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-parts")?;
    let mut files = vec![
        (
            "lib/shop/store.rb".to_owned(),
            "module Shop\n  class Store\n    def initialize(a)\n      @a = a\n    end\n  end\nend\n".to_owned(),
        ),
        (
            "lib/shop/use.rb".to_owned(),
            "module Shop\n  class Use\n    def make\n      Shop::Store.new(1)\n    end\n  end\nend\n".to_owned(),
        ),
    ];
    for part in ["Row", "Cell", "Lock", "Page", "Rack"] {
        files.push((
            format!("lib/shop/store/{}.rb", part.to_lowercase()),
            format!("module Shop\n  class Store\n    class {part}\n      def go; end\n    end\n  end\nend\n"),
        ));
    }
    let files: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    write(&root, &files)?;
    let found = targets(&root, "Shop.Use.make")?;
    assert!(
        found.contains(&"Store lib/shop/store.rb:2".to_owned()),
        "{found:?}"
    );
    assert!(
        !found.iter().any(|target| target.contains("/store/")),
        "{found:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: constant constructors, those that hand on to another class, and `const Row.named(1)`.
#[test]
fn dart_constructors_of_every_form_are_called() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-constructors")?;
    write(
        &root,
        &[(
            "lib/row.dart",
            "class Row {\n  final int id;\n  const Row(this.id);\n  const Row._(this.id);\n  const Row.named(this.id) : assert(id > 0);\n  factory Row.other(int id) = Sub.made;\n}\nclass Sub extends Row {\n  const Sub.made(int id) : super(id);\n}\nconst first = Row._(1);\nvoid plain() => Row.named(1);\nvoid constant() => const Row.named(1);\nvoid created() => new Row._(1);\nvoid handed() => Row.other(1);\nvoid bare() => const Row(1);\n",
        )],
    )?;
    for (caller, expected) in [
        ("first", "_ lib/row.dart:4"),
        ("plain", "named lib/row.dart:5"),
        ("constant", "named lib/row.dart:5"),
        ("created", "_ lib/row.dart:4"),
        ("handed", "other lib/row.dart:6"),
        ("bare", "Row lib/row.dart:1"),
    ] {
        assert_eq!(targets(&root, caller)?, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Solidity: `Denied.selector` names the error or event, also one of an interface above.
#[test]
fn solidity_selectors_name_errors_and_events() -> TestResult {
    let root = support::exclusive_dir("receiver-solidity-selectors")?;
    write(
        &root,
        &[(
            "Vault.sol",
            "interface IVault {\n  error Denied();\n  event Told(uint256 a);\n}\ncontract Vault is IVault {\n  function open() external { halt(Denied.selector); }\n  function tell() external returns (bytes32) { return Told.selector; }\n  function halt(bytes4 a) internal {}\n}\n",
        )],
    )?;
    for (caller, expected) in [
        ("Vault.open", "Denied Vault.sol:2"),
        ("Vault.tell", "Told Vault.sol:3"),
    ] {
        let found = targets(&root, caller)?;
        let named = |target: &String| target.trim_end_matches('?') == expected;
        assert!(found.iter().any(named), "{caller}: {found:?}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Java: what a factory of the platform makes is no class of the project, and of several classes
/// with the name of an argument one has to fit.
#[test]
fn java_values_of_the_platform_are_no_project_classes() -> TestResult {
    let root = support::exclusive_dir("receiver-java-platform")?;
    write(
        &root,
        &[
            (
                "Out.java",
                "package j;\nclass Element {}\ninterface Module {}\nclass Out {\n  String put(Object a) { return null; }\n  String put(Element a) { return null; }\n  void make(Module... a) {}\n  void make(Iterable<Module> a) {}\n}\n",
            ),
            (
                "Use.java",
                "package j;\nimport java.util.Calendar;\nimport java.util.EnumSet;\nclass Use {\n  void one(Out o) { o.put(Calendar.getInstance()); }\n  void two(Out o) { o.put(EnumSet.allOf(Kind.class)); }\n  void three(Out o) { o.put(Thread.State.NEW); }\n  void four(Out o) {\n    class A implements Module {}\n    o.make(new A());\n  }\n  void five(Out o) {\n    class A implements Module { int b; }\n    o.make(new A());\n  }\n}\n",
            ),
        ],
    )?;
    for (caller, method, expected) in [
        ("one", "put", "put Out.java:5"),
        ("two", "put", "put Out.java:5"),
        ("three", "put", "put Out.java:5"),
        ("four", "make", "make Out.java:7"),
        ("five", "make", "make Out.java:7"),
    ] {
        let mut found = targets(&root, &format!("Use.{caller}"))?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `catch (Fail e)`, `x instanceof Row r` and `x is Row r` declare a name with a type, up to the
/// end of the handler or of the block. Before, a field of that name was taken.
#[test]
fn handlers_and_type_tests_type_their_names() -> TestResult {
    let root = support::exclusive_dir("receiver-tested-names")?;
    write(
        &root,
        &[
            (
                "Own.java",
                "class Row { void go() {} }\nclass Fail extends Exception { Row row() { return null; } void go() {} }\nclass Slip extends Exception { void go() {} }\nclass Own {\n  Row e;\n  void open() throws Fail, Slip {}\n  void one() { try { open(); } catch (final Fail e) { e.go(); e.row().go(); } }\n  void behind() { try { open(); } catch (Fail e) { } e.go(); }\n  void both() { try { open(); } catch (Fail | Slip e) { e.go(); } }\n  void test(Object a) { if (a instanceof Row r) { r.go(); } }\n  void not(Object a) { if (!(a instanceof Slip s)) return; s.go(); }\n}\n",
            ),
            (
                "Own.cs",
                "class Row { public void Go() {} }\nclass Cell { public void Go() {} }\nclass Fail : System.Exception { public void Go() {} }\nclass Own {\n  void One() { try { } catch (Fail e) when (e.HResult > 1) { e.Go(); } }\n  void Test(object a) { if (a is Row r) r.Go(); }\n  void Not(object a) { if (a is not Cell c) return; c.Go(); }\n  object Arms(object a) { return a switch { Row r => r.Go(), Cell r => null }; }\n  object Second(object a) { return a switch { Row r => null, Cell r => r.Go() }; }\n}\n",
            ),
        ],
    )?;
    let (row, fail) = ("go Own.java:1", "go Own.java:2");
    assert_members(&root, "Own.one", &[fail, "row Own.java:2", row], &[])?;
    assert_members(&root, "Own.behind", &[row], &[fail])?;
    assert_members(&root, "Own.both", &[], &[row])?;
    assert_members(&root, "Own.test", &[row], &[fail])?;
    assert_members(&root, "Own.not", &["go Own.java:3"], &[row, fail])?;
    let (row, cell) = ("Go Own.cs:1", "Go Own.cs:2");
    assert_members(&root, "Own.One", &["Go Own.cs:3"], &[row, cell])?;
    assert_members(&root, "Own.Test", &[row], &[cell])?;
    assert_members(&root, "Own.Not", &[cell], &[row])?;
    assert_members(&root, "Own.Arms", &[row], &[cell])?;
    assert_members(&root, "Own.Second", &[cell], &[row])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// `((Dep) s).key().equals(k)` calls the result of `key`, a comment in a parameter list is no
/// parameter, and no call reaches a method with another number of parameters.
#[test]
fn casts_implementations_and_comments_keep_their_parameters() -> TestResult {
    let root = support::exclusive_dir("receiver-cast-steps")?;
    write(
        &root,
        &[
            (
                "Own.java",
                "class Key { public boolean equals(Object o) { return true; } int size() { return 1; } }\nclass Dep { Key key() { return null; } public boolean equals(Object o) { return true; } int size() { return 2; } }\ninterface Job {\n  void run(int a);\n}\nclass Print implements Job {\n  public void run(int a) {}\n  void run(int a, int b) {}\n}\nclass Own {\n  boolean cast(Object s, Key k) { return ((Dep) s).key().equals(k); }\n  int plain(Object s) { return ((Dep) s).size(); }\n  void once(Job j, Other o) { j.run(o.x()); }\n}\ninterface Get {\n  String get();\n}\ninterface Shard extends Get {\n  String get(int i);\n}\nclass Held extends java.util.ArrayList<String> {\n  void add(int a, int b, int c) {}\n}\nclass More {\n  String shard(Shard s) { return s.get(); }\n  void library(Held h) { h.add(\"x\"); }\n  void own(Held h) { h.add(1, 2, 3); }\n}\nclass Part implements Shard {\n  public String get() { return null; }\n  public String get(int i) { return null; }\n}\n",
            ),
            (
                "Own.cs",
                "class Row {}\nclass Out {\n  public void To(\n    Row a,\n    // The first, the second, the third\n    int level = 1) {}\n  public void To(Row a, int b, int c, int d) {}\n}\nclass Own { void All(Out o, Row r) { o.To(r, 1); } }\n",
            ),
        ],
    )?;
    assert_members(
        &root,
        "Own.cast",
        &["key Own.java:2", "equals Own.java:1"],
        &["equals Own.java:2"],
    )?;
    assert_members(
        &root,
        "Own.plain",
        &["size Own.java:2"],
        &["size Own.java:1"],
    )?;
    assert_members(
        &root,
        "Own.once",
        &["run Own.java:4", "run Own.java:7"],
        &["run Own.java:8"],
    )?;
    let (held, shard) = ("add Own.java:22", "get Own.java:19");
    assert_members(&root, "More.library", &[], &[held])?;
    assert_members(&root, "More.own", &[held], &[])?;
    assert_members(
        &root,
        "More.shard",
        &["get Own.java:16"],
        &[shard, "get Own.java:31"],
    )?;
    assert_members(&root, "Own.All", &["To Own.cs:3"], &["To Own.cs:7"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// Findings of a review: what a wrong form, a wrong place or a wrong order of overloads made
/// certain. `caller method lines`, `?` where the source leaves several.
#[test]
fn overloads_are_certain_only_where_the_language_decides() -> TestResult {
    let root = support::exclusive_dir("receiver-overload-review")?;
    write(
        &root,
        &[
            (
                "One.java",
                "package app;\nimport lib.RowImpl;\nimport java.util.List;\nclass Row { void go() {} }\nclass Cell { void go() {} }\nclass Node {}\nclass Leaf extends Node {}\nclass Base {\n  void visit(Object o) {}\n  void visit(Node n) {}\n  void put(Node n) {}\n}\nclass Sub extends Base {\n  void visit(Leaf l) {}\n  void put(Object o) {}\n}\nclass Table { Row[] all; }\ninterface Source<T> extends lib.Source<T> {}\nclass Holder { static class Factory<P> implements Source<P> {} }\nclass Real<K> extends Holder.Factory<List<Source<K>>> {}\nclass Out {\n  void log(String... parts) {}\n  void log(Object one) {}\n  void add(Row one) {}\n  void add(Row[] many) {}\n  void have(Row one) {}\n  void have(Object one) {}\n  void from(Source<?> a) {}\n  void from(lib.Source<?> a) {}\n  void take(Row one) {}\n  void take(Class<?> one) {}\n}\nclass One {\n  Cell r;\n  Row[] rows;\n  static Row make(int a) { return null; }\n  void behind(Object o) { if (o instanceof Row r) { } r.go(); }\n  void loop(Object o) { while (o instanceof Row r) { o = null; } r.go(); }\n  void left(Object o) { if (!(o instanceof Row r)) return; r.go(); }\n  void own(Out o, List<Row> rows) { o.add(this.rows); }\n  void other(Out o, Table table, Row[] all) { o.add(table.all); o.add(all[0]); }\n  void made(Out o) { var made = new Row[3]; o.add(made); }\n  void last(Out o) { o.log(\"x\"); }\n  void above(Sub s) { s.visit(new Node()); }\n  void wider(Sub s) { s.put(new Node()); }\n  void unseen(Out o) { o.have(new RowImpl()); }\n  void deeper(Out o) { o.from(new Real<String>()); }\n  void result(Out o) { var row = One.make(1); o.take(row); }\n  void listed(Out o, Class<?>... types) { o.take(types[0]); }\n}\n",
            ),
            (
                "Two.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace App;\npublic delegate void Handler(Row row);\npublic class Row { public void Go() {} }\npublic class Cell { public void Go() {} }\npublic class Key { public static implicit operator Key(string s) => new Key(); }\npublic class Paper {\n  public void Num(byte b) {}\n  public void Num(long b) {}\n  public void Wide(long b) {}\n  public void Wide(object b) {}\n  public void Big(long b) {}\n  public void Big(ulong b) {}\n  public void Get(Key k) {}\n  public void Get(object k) {}\n  public void Opt(int? value) {}\n  public void Opt(object value) {}\n  public void On(Handler h) {}\n  public void On(object h) {}\n  public void Check(bool ok) {}\n  public void Check((bool ok, string text) pair) {}\n  public void Many(IEnumerable<Row> rows, int level = 1) {}\n  public void Many(IEnumerable<Cell> cells) {}\n  public void Log(string s) {}\n}\npublic static class PaperExtensions {\n  public static void Save(this Paper paper, Handler? handler = null, bool dispose = false) {}\n  public static void Save(this Paper paper, Action<HostBuilderContext, LoggerConfiguration> configureLogger, bool preserveStaticLogger = false, bool writeToProviders = false) {}\n  public static void Map(this Paper paper, string keyPropertyName, string defaultKey, Action<string, LoggerSinkConfiguration> configure, int? sinkMapCountLimit = null, bool restricted = false) {}\n  public static void Map(this Paper paper, string keyPropertyName, Action<string, LoggerSinkConfiguration> configure, int? sinkMapCountLimit = null, bool restrictedToMinimum = false) {}\n  public static void Map<TKey>(this Paper paper, string keyPropertyName, Action<TKey, LoggerSinkConfiguration> configure, int? sinkMapCountLimit = null, bool restrictedToMinimum = false) {}\n}\npublic class Two {\n  Row row;\n  void Said(Paper p) { p.Log(\"this is Cell row\"); row.Go(); }\n  void Noted() { /* a is Cell row */ row.Go(); }\n  void Num(Paper p) { p.Num(1); }\n  void Unsigned(Paper p, uint n) { p.Wide(n); }\n  void Big(Paper p) { p.Big(1UL); }\n  void Text(Paper p) { p.Get(\"x\"); }\n  void Null(Paper p) { p.Opt(null); }\n  void Handles(Paper p) { p.On(r => { }); }\n  void Pair(Paper p, int a, string s) { p.Check((a > 1, s)); }\n  void Listed(Paper p) { var rows = new List<Row>(); p.Many(rows); }\n  void Saves(Paper p) { p.Save((_, _) => { }); }\n  void Maps(Paper p) { p.Map(\"a\", (_, _) => { }, sinkMapCountLimit: 1); }\n}\n",
            ),
            (
                "Four.cs",
                "using System;\nusing System.IO;\nnamespace Four;\npublic interface IEnricher {}\npublic static class Context {\n  public static void Push(IEnricher one) {}\n  public static void Push(params IEnricher[] many) {}\n  public static void Push(params ReadOnlySpan<IEnricher> many) {}\n}\npublic class Scalar {\n  public static void Render(object value, TextWriter output) {}\n  public static void Render<T>(T value, TextWriter output) where T : struct {}\n}\npublic class Four {\n  void Spans() { ReadOnlySpan<IEnricher> many = [null]; Context.Push(many); }\n  void One(IEnricher one) { Context.Push(one); }\n  void Unseen(Lib.Event e, TextWriter w) { Scalar.Render(e.Stamp.Utc, w); }\n  void Boxed(object o, TextWriter w) { Scalar.Render(o, w); }\n}\n",
            ),
            (
                "Five.cs",
                "using System;\nusing System.Collections.Generic;\nnamespace Five;\npublic struct Point { }\npublic class Base5 { }\npublic class Row5 : Base5 { public void Go() {} }\npublic class Cell5 { public void Go() {} }\npublic interface IEntity { }\npublic class Known : IEntity { }\npublic class Result<T> { public static implicit operator Result<T>(T value) => null; }\npublic class Money { public static implicit operator Money(decimal d) => null; public static implicit operator Money(Base5 b) => null; }\npublic class Table5 { public int? Count; public int? Size() => null; }\npublic class Sheet5 {\n  public void Dt(DateTime p) {}\n  public void Dt(object p) {}\n  public void Nd(DateTime? p) {}\n  public void Nd(object p) {}\n  public void Lb(Lib.Thing p) {}\n  public void Lb(object p) {}\n  public void Pt(Point p) {}\n  public void Pt(object p) {}\n  public void Nn(int b) {}\n  public void Nn(object b) {}\n  public void Nq(int b) {}\n  public void Nq(int? b) {}\n  public void By(byte b) {}\n  public void By(object b) {}\n  public void Bd(byte b) {}\n  public void Bd(double b) {}\n  public void Ui(uint b) {}\n  public void Ui(object b) {}\n  public void Il(int b) {}\n  public void Il(long b) {}\n  public void Iu(int b) {}\n  public void Iu(uint b) {}\n  public void Rs(Result<Row5> p) {}\n  public void Rs(object p) {}\n  public void Pay(Money m) {}\n  public void Pay(object m) {}\n  public void Cn<T>(T p) where T : struct {}\n  public void Cn(object p) {}\n  public void Ce<T>(T p) where T : IEntity {}\n  public void Ce(object p) {}\n  public void Ad(Row5 p) {}\n  public void Ad(Row5[] p, bool flag = false) {}\n  public void Ni(int p) {}\n  public void Ni(int? p, bool flag = false) {}\n}\npublic class Five {\n  Cell5 node;\n  void NoDate(Sheet5 s) { s.Dt(null); }\n  void MaybeDate(Sheet5 s) { s.Nd(null); }\n  void NoThing(Sheet5 s) { s.Lb(null); }\n  void NoPoint(Sheet5 s) { s.Pt(null); }\n  void MaybePoint(Sheet5 s, Point? p) { s.Pt(p); }\n  void Boxed(Sheet5 s, int? n) { s.Nn(n); }\n  void Plain(Sheet5 s, int n) { s.Nn(n); }\n  void Filled(Sheet5 s, int? n) { s.Nn(n ?? 1); }\n  void Field(Sheet5 s, Table5 t) { s.Nn(t.Count); }\n  void Called(Sheet5 s, Table5 t) { s.Nn(t.Size()); }\n  void Kept(Sheet5 s, int? n) { s.Nq(n); }\n  void Wide(Sheet5 s) { s.By(300); }\n  void Fits(Sheet5 s) { s.By(2 * 100); }\n  void Double(Sheet5 s) { s.Bd(300); }\n  void Minus(Sheet5 s) { s.Ui(-1); }\n  void Long(Sheet5 s) { s.Il(5000000000); }\n  void Unsigned(Sheet5 s) { s.Iu(0xFFFFFFFF); }\n  void Wrapped(Sheet5 s, Row5 row) { s.Rs(row); }\n  void Other(Sheet5 s, Cell5 cell) { s.Rs(cell); }\n  void Pays(Sheet5 s) { s.Pay(5); }\n  void Above(Sheet5 s, Row5 row) { s.Pay(row); }\n  void Free(Sheet5 s) { s.Pay(\"x\"); }\n  void Class(Sheet5 s) { s.Cn(\"x\"); }\n  void Number(Sheet5 s) { s.Cn(5); }\n  void NoEntity(Sheet5 s, Row5 row) { s.Ce(row); }\n  void Entity(Sheet5 s, Known known) { s.Ce(known); }\n  void Unproven(Sheet5 s, Lib.Thing thing) { s.Ce(thing); }\n  void Many(Sheet5 s, Lib.Thing t) { s.Ad(t.Get()); }\n  void Maybe(Sheet5 s, Lib.Thing t) { s.Ni(t.Get()); }\n  void Loop(object o) { while (o is Row5 node) { o = null; } node.Go(); }\n  void Lambda(List<object> l) { l.Find(x => x is Row5 node); node.Go(); }\n  void Inside(List<object> l) { l.Find(x => x is Row5 node && node.Go()); }\n  void Block(object o) { if (!(o is Row5 node)) return; node.Go(); }\n}\n",
            ),
            (
                "Six.java",
                "package six;\nclass Row6 { boolean go() { return true; } }\nclass Cell6 { boolean go() { return true; } }\nclass Sheet6 {\n  void remove(int at) {}\n  void remove(Object one) {}\n}\nclass Six {\n  Cell6 r;\n  void packed(Sheet6 s, Integer n) { s.remove(n); }\n  void plain(Sheet6 s, int n) { s.remove(n); }\n  void both(Object o, boolean b) { if (!(o instanceof Row6 r) && b) return; r.go(); }\n  void one(Object o, boolean b) { if (!(o instanceof Row6 r) || b) return; r.go(); }\n  void any(Object o, boolean b) { if (o instanceof Row6 r || b) { r.go(); } }\n  void leaves(Object o) { if (!(o instanceof Row6 r)) { if (o == null) return; else throw new Error(); } r.go(); }\n  void stays(Object o) { if (!(o instanceof Row6 r)) { if (o == null) return; } r.go(); }\n}\n",
            ),
            (
                "Seven.kt",
                "package seven\nclass Sheet7 {\n  fun a(x: Byte) {}\n  fun a(x: Any) {}\n  fun b(x: Int) {}\n  fun b(x: Long) {}\n  fun c(x: String) {}\n  fun c(x: Any?) {}\n}\nclass Seven {\n  fun wide(s: Sheet7) { s.a(300) }\n  fun fits(s: Sheet7) { s.a(-5) }\n  fun long(s: Sheet7) { s.b(5000000000) }\n  fun none(s: Sheet7) { s.c(null) }\n}\n",
            ),
            (
                "Three.kt",
                "package app\nclass Sheet {\n  fun ch(c: Char) {}\n  fun ch(i: Int) {}\n  fun run(args: List<String>) {}\n  fun run(arg: String) {}\n  fun wide(x: Long) {}\n  fun wide(x: Any) {}\n  fun opt(a: Int?) {}\n  fun opt(a: Any?) {}\n}\nclass Three {\n  fun letter(s: Sheet, c: Char) { s.ch(c + 1) }\n  fun joined(s: Sheet, args: List<String>) { s.run(args + \"--verbose\") }\n  fun whole(s: Sheet, n: Int) { s.wide(n) }\n  fun none(s: Sheet) { s.opt(null) }\n}\n",
            ),
        ],
    )?;
    for (caller, method, expected) in [
        ("One.behind", "go", &["go One.java:5"][..]),
        ("One.loop", "go", &["go One.java:5"][..]),
        ("One.left", "go", &["go One.java:4"][..]),
        ("One.own", "add", &["add One.java:25"][..]),
        (
            "One.other",
            "add",
            &["add One.java:24", "add One.java:25"][..],
        ),
        ("One.made", "add", &["add One.java:25"][..]),
        ("One.last", "log", &["log One.java:23"][..]),
        ("One.above", "visit", &["visit One.java:10"][..]),
        ("One.wider", "put", &["put One.java:11"][..]),
        (
            "One.unseen",
            "have",
            &["have One.java:26?", "have One.java:27?"][..],
        ),
        ("One.deeper", "from", &["from One.java:28"][..]),
        ("One.result", "take", &["take One.java:30"][..]),
        ("One.listed", "take", &["take One.java:31"][..]),
        ("Two.Said", "Go", &["Go Two.cs:5"][..]),
        ("Two.Noted", "Go", &["Go Two.cs:5"][..]),
        ("Two.Num", "Num", &["Num Two.cs:9"][..]),
        ("Two.Unsigned", "Wide", &["Wide Two.cs:11"][..]),
        ("Two.Big", "Big", &["Big Two.cs:14"][..]),
        ("Two.Text", "Get", &["Get Two.cs:15"][..]),
        ("Two.Null", "Opt", &["Opt Two.cs:17"][..]),
        ("Two.Handles", "On", &["On Two.cs:19"][..]),
        (
            "Two.Pair",
            "Check",
            &["Check Two.cs:21?", "Check Two.cs:22?"][..],
        ),
        (
            "Two.Listed",
            "Many",
            &["Many Two.cs:23?", "Many Two.cs:24?"][..],
        ),
        ("Two.Saves", "Save", &["Save Two.cs:29"][..]),
        ("Two.Maps", "Map", &["Map Two.cs:31"][..]),
        ("Four.Spans", "Push", &["Push Four.cs:8"][..]),
        ("Four.One", "Push", &["Push Four.cs:6"][..]),
        (
            "Four.Unseen",
            "Render",
            &["Render Four.cs:11?", "Render Four.cs:12?"][..],
        ),
        ("Four.Boxed", "Render", &["Render Four.cs:11"][..]),
        ("Three.letter", "ch", &["ch Three.kt:3"][..]),
        (
            "Three.joined",
            "run",
            &["run Three.kt:5?", "run Three.kt:6?"][..],
        ),
        ("Three.whole", "wide", &["wide Three.kt:8"][..]),
        ("Three.none", "opt", &["opt Three.kt:9"][..]),
        ("Five.NoDate", "Dt", &["Dt Five.cs:15"][..]),
        ("Five.MaybeDate", "Nd", &["Nd Five.cs:16"][..]),
        (
            "Five.NoThing",
            "Lb",
            &["Lb Five.cs:18?", "Lb Five.cs:19?"][..],
        ),
        ("Five.NoPoint", "Pt", &["Pt Five.cs:21"][..]),
        ("Five.MaybePoint", "Pt", &["Pt Five.cs:21"][..]),
        ("Five.Boxed", "Nn", &["Nn Five.cs:23"][..]),
        ("Five.Plain", "Nn", &["Nn Five.cs:22"][..]),
        ("Five.Filled", "Nn", &["Nn Five.cs:22"][..]),
        ("Five.Field", "Nn", &["Nn Five.cs:23"][..]),
        ("Five.Called", "Nn", &["Nn Five.cs:23"][..]),
        ("Five.Kept", "Nq", &["Nq Five.cs:25"][..]),
        ("Five.Wide", "By", &["By Five.cs:27"][..]),
        ("Five.Fits", "By", &["By Five.cs:26"][..]),
        ("Five.Double", "Bd", &["Bd Five.cs:29"][..]),
        ("Five.Minus", "Ui", &["Ui Five.cs:31"][..]),
        ("Five.Long", "Il", &["Il Five.cs:33"][..]),
        ("Five.Unsigned", "Iu", &["Iu Five.cs:35"][..]),
        ("Five.Wrapped", "Rs", &["Rs Five.cs:36"][..]),
        ("Five.Other", "Rs", &["Rs Five.cs:37"][..]),
        ("Five.Pays", "Pay", &["Pay Five.cs:38"][..]),
        ("Five.Above", "Pay", &["Pay Five.cs:38"][..]),
        ("Five.Free", "Pay", &["Pay Five.cs:39"][..]),
        ("Five.Class", "Cn", &["Cn Five.cs:41"][..]),
        ("Five.Number", "Cn", &["Cn Five.cs:40"][..]),
        ("Five.NoEntity", "Ce", &["Ce Five.cs:43"][..]),
        ("Five.Entity", "Ce", &["Ce Five.cs:42"][..]),
        (
            "Five.Unproven",
            "Ce",
            &["Ce Five.cs:42?", "Ce Five.cs:43?"][..],
        ),
        ("Five.Many", "Ad", &["Ad Five.cs:44?", "Ad Five.cs:45?"][..]),
        (
            "Five.Maybe",
            "Ni",
            &["Ni Five.cs:46?", "Ni Five.cs:47?"][..],
        ),
        ("Five.Loop", "Go", &["Go Five.cs:7"][..]),
        ("Five.Lambda", "Go", &["Go Five.cs:7"][..]),
        ("Five.Inside", "Go", &["Go Five.cs:6"][..]),
        ("Five.Block", "Go", &["Go Five.cs:6"][..]),
        ("Six.packed", "remove", &["remove Six.java:6"][..]),
        ("Six.plain", "remove", &["remove Six.java:5"][..]),
        ("Six.both", "go", &["go Six.java:3"][..]),
        ("Six.one", "go", &["go Six.java:2"][..]),
        ("Six.any", "go", &["go Six.java:3"][..]),
        ("Six.leaves", "go", &["go Six.java:2"][..]),
        ("Six.stays", "go", &["go Six.java:3"][..]),
        ("Seven.wide", "a", &["a Seven.kt:4"][..]),
        ("Seven.fits", "a", &["a Seven.kt:3"][..]),
        ("Seven.long", "b", &["b Seven.kt:6"][..]),
        ("Seven.none", "c", &["c Seven.kt:8"][..]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with(&format!("{method} ")));
        found.sort();
        assert_eq!(found, expected, "{caller}");
    }
    // More overloads than anyone writes by hand are not compared for each call.
    let visitor = |count: usize| {
        let methods: String = (0..count)
            .map(|at| format!("  void visit(Leaf{at} leaf) {{}}\n"))
            .collect();
        let leaves: String = (0..count)
            .map(|at| format!("class Leaf{at} {{ void accept(Walk w) {{ w.visit(this); }} }}\n"))
            .collect();
        format!("package walk;\nclass Walk {{\n{methods}}}\n{leaves}")
    };
    for (count, decided) in [(200, true), (300, false)] {
        write(&root, &[("Walk.java", visitor(count).as_str())])?;
        let found = targets(&root, "Leaf7.accept")?;
        assert_eq!(
            found.contains(&"visit Walk.java:10".to_owned()),
            decided,
            "{count}"
        );
    }
    // Arguments of thousands of brackets and conditions end the reading, not the program.
    let deep = |text: String| {
        format!("class Deep {{ void f(int a) {{}} void g(int b) {{ f({text}); }} }}\n")
    };
    for text in [
        format!("{}b{}", "(".repeat(5_000), ")".repeat(5_000)),
        format!("{}1", "b == 1 ? 1 : ".repeat(5_000)),
    ] {
        write(&root, &[("Deep.java", deep(text).as_str())])?;
        let mut found = targets(&root, "One.last")?;
        found.retain(|target| target.starts_with("log "));
        assert_eq!(found, ["log One.java:23"]);
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

/// `with()` takes no argument and is the first choice without one, beside `with(Module...)`.
#[test]
fn an_empty_parameter_list_takes_no_argument() -> TestResult {
    let root = support::exclusive_dir("receiver-empty-parameters")?;
    write(
        &root,
        &[(
            "Build.java",
            "interface Module {}\nclass Net implements Module {}\ninterface Build {\n  Build with(Module... more);\n  Build with();\n  Build with(Iterable<? extends Module> more);\n}\nclass Use {\n  void one(Build b) { b.with(new Net()); }\n  void two(Build b) { b.with(new Net(), new Net()); }\n  void none(Build b) { b.with(); }\n}\n",
        )],
    )?;
    let (many, bare, list) = (
        "with Build.java:4",
        "with Build.java:5",
        "with Build.java:6",
    );
    assert_members(&root, "one", &[many], &[bare, list])?;
    assert_members(&root, "two", &[many], &[bare, list])?;
    assert_members(&root, "none", &[bare], &[many, list])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn nested_supertypes_are_the_nested_type_not_its_holder() -> TestResult {
    let root = support::exclusive_dir("receiver-nested-supertype")?;
    write(
        &root,
        &[
            (
                "a.kt",
                "package k\n\nopen class Holder {\n    fun go() {}\n    open class Base {\n        fun go() {}\n    }\n    interface Face<T> {\n        fun act()\n    }\n    fun act() {}\n}\n",
            ),
            (
                "b.kt",
                "package k\n\nclass Heir : Holder.Base(), Holder.Face<Heir> {\n    fun fromBase() {\n        super.go()\n    }\n\n    fun fromFace() {\n        this.act()\n    }\n}\n",
            ),
            (
                "src/Outer.java",
                "class Outer {\n    interface Role<T> { default void play() {} }\n    void play() {}\n}\n",
            ),
            (
                "src/Actor.java",
                "class Actor implements Outer.Role<Actor> {\n    void fromRole() { this.play(); }\n}\n",
            ),
        ],
    )?;
    assert_members(&root, "fromBase", &["go a.kt:6"], &["go a.kt:4"])?;
    assert_members(&root, "fromFace", &["act a.kt:9"], &["act a.kt:11"])?;
    assert_members(
        &root,
        "fromRole",
        &["play src/Outer.java:2"],
        &["play src/Outer.java:3"],
    )?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn awaited_calls_with_type_arguments_keep_their_target() -> TestResult {
    let root = support::exclusive_dir("receiver-awaited-type-arguments")?;
    let calls = "import { Api, load } from './api'\n\nexport async function viaMember(api: Api) {\n  return await api.get<User>('/u')\n}\n\nexport async function viaName() {\n  const user = await load<User>('/u')\n}\n\nexport function negated(api: Api) {\n  return !api.ready<User>()\n}\n\nexport async function bound() {\n  const api = await open<Api>()\n  api.get('/v')\n}\n\nfunction open<T>(): Promise<Api> {\n  return null as never\n}\n";
    write(
        &root,
        &[
            (
                "api.ts",
                "export class Api {\n  async get<T>(path: string): Promise<T> { return null as T }\n  ready<T>(): boolean { return true }\n}\n\nexport class Decoy {\n  async get<T>(path: string): Promise<T> { return null as T }\n  ready<T>(): boolean { return true }\n}\n\nexport async function load<T>(path: string): Promise<T> { return null as T }\n",
            ),
            ("skim.ts", calls),
            ("tree.tsx", calls),
        ],
    )?;
    for file in ["skim.ts", "tree.tsx"] {
        let caller = |name: &str| format!("{file}::{name}");
        for (name, target, decoy) in [
            ("viaMember", "get api.ts:2", "get api.ts:7"),
            ("negated", "ready api.ts:3", "ready api.ts:8"),
            ("bound", "get api.ts:2", "get api.ts:7"),
        ] {
            assert_members(&root, &caller(name), &[target], &[decoy])?;
        }
        let output = support::command(BINARY, &root)
            .args(["show", &caller("viaName"), "-C"])
            .arg(&root)
            .output()?;
        let card = String::from_utf8(output.stdout)?;
        // A call, not only a use of the function as a value.
        assert!(
            card.lines().any(|line| line.trim() == "> load api.ts:11"),
            "{card}"
        );
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn parameters_of_a_type_hide_no_function() -> TestResult {
    let root = support::exclusive_dir("receiver-type-level-parameters")?;
    let source = "function fail(text: string): void {}\n\nexport function viaType(run: (fail: string) => void): void {\n  fail('a')\n}\n\nexport function viaCast(value: unknown): void {\n  fail('b')\n  const run = value as { on(fail: number): void; (fail: string): void }\n}\n\nexport function hidden(fail: (text: string) => void): void {\n  fail('c')\n}\n";
    write(&root, &[("skim.ts", source), ("tree.tsx", source)])?;
    for file in ["skim.ts", "tree.tsx"] {
        for name in ["viaType", "viaCast"] {
            assert_members(
                &root,
                &format!("{file}::{name}"),
                &[&format!("fail {file}:1")],
                &[],
            )?;
        }
        assert_members(
            &root,
            &format!("{file}::hidden"),
            &[],
            &[&format!("fail {file}:1")],
        )?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn this_reaches_members_of_an_interface_merged_into_the_class() -> TestResult {
    let root = support::exclusive_dir("receiver-merged-class")?;
    write(
        &root,
        &[(
            "queue.ts",
            "export class Queue extends EventTarget {\n  start(): void { this.listen('a') }\n}\nexport interface Queue {\n  listen(name: string): void\n}\nexport class Decoy {\n  listen(name: string): void {}\n}\nnamespace Other {\n  export interface Lone {\n    ping(): void\n  }\n}\nexport class Lone extends EventTarget {\n  go(): void { this.ping() }\n}\n",
        )],
    )?;
    assert_members(
        &root,
        "Queue.start",
        &["listen queue.ts:5"],
        &["listen queue.ts:8"],
    )?;
    assert_members(&root, "Lone.go", &[], &["ping queue.ts:12"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn an_annotation_types_the_parameters_of_the_assigned_function() -> TestResult {
    let root = support::exclusive_dir("receiver-annotated-function")?;
    let source = "import { Context, Handler, Other } from './context'\n\nexport const named: Handler = (c) => { c.header() }\nexport const inline: (c: Context) => void = (x) => { x.header() }\nexport const either: Handler = named ? (x) => { x.header() } : function (y) { y.status() }\nexport class Box { run: Handler = (c) => { c.header() } }\nexport const other: Other = (c) => { c.header() }\nexport const second: Handler = (c, d) => { d.header() }\nexport const unknown: Missing = (c) => { c.header() }\n";
    write(
        &root,
        &[
            (
                "context.ts",
                "export class Context {\n  header(): void {}\n  status(): void {}\n}\nexport class Decoy {\n  header(): void {}\n}\nexport type Handler = (c: Context) => void\nexport type Other = (c: Decoy) => void\n",
            ),
            ("skim.ts", source),
            ("tree.tsx", source),
        ],
    )?;
    let (header, status, decoy) = (
        "header context.ts:2",
        "status context.ts:3",
        "header context.ts:6",
    );
    for file in ["skim.ts", "tree.tsx"] {
        let caller = |name: &str| format!("{file}::{name}");
        assert_members(&root, &caller("named"), &[header], &[decoy])?;
        assert_members(&root, &caller("inline"), &[header], &[decoy])?;
        assert_members(&root, &caller("either"), &[header, status], &[decoy])?;
        assert_members(&root, &caller("Box.run"), &[header], &[decoy])?;
        assert_members(&root, &caller("other"), &[decoy], &[header])?;
        assert_members(&root, &caller("second"), &[], &[header, decoy])?;
        assert_members(&root, &caller("unknown"), &[], &[header, decoy])?;
    }
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn the_field_before_a_member_decides_over_the_member_name() -> TestResult {
    let root = support::exclusive_dir("receiver-field-evidence")?;
    write(
        &root,
        &[
            (
                "context.ts",
                "import { Request } from './request'\nexport class Context {\n  get req(): Request { return null as never }\n  json(): void {}\n}\nexport class Left { side: Request }\nexport class Right { side: Context }\n",
            ),
            (
                "request.ts",
                "export class Request {\n  json(): void {}\n  body(): void {}\n}\n",
            ),
            (
                "use.ts",
                "import { Context, Left, Right } from './context'\n\nexport function through(c) {\n  c.req.json()\n}\n\nexport function direct(c) {\n  c.json()\n}\n\nexport function missing(c) {\n  c.req.side()\n}\n\nexport function ambiguous(c) {\n  c.side.body()\n}\n",
            ),
        ],
    )?;
    assert_members(
        &root,
        "through",
        &["json request.ts:2"],
        &["json context.ts:4"],
    )?;
    assert_members(
        &root,
        "direct",
        &["json context.ts:4"],
        &["json request.ts:2"],
    )?;
    assert_members(&root, "missing", &[], &["side context.ts"])?;
    assert_members(&root, "ambiguous", &[], &["body request.ts:3"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

#[test]
fn aliases_that_name_each_other_end() -> TestResult {
    let root = support::exclusive_dir("receiver-alias-circle")?;
    write(
        &root,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"circle\"\nversion = \"0.1.0\"\n",
            ),
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub fn circle(x: a::T) { x.go() }\npub fn chain(x: a::Outer) { x.go() }\n",
            ),
            (
                "src/a.rs",
                "pub type T = crate::b::T;\npub type Outer = crate::b::Inner;\n",
            ),
            (
                "src/b.rs",
                "pub type T = crate::a::T;\npub type Inner = Real;\npub struct Real;\nimpl Real {\n    pub fn go(&self) {}\n}\n",
            ),
            (
                "web/a.ts",
                "import { T as U } from './b'\nexport type T = U\nexport function turn(x: T) {\n  x.go()\n}\n",
            ),
            (
                "web/b.ts",
                "import { T as U } from './a'\nexport type T = U\n",
            ),
        ],
    )?;
    assert_members(&root, "circle", &[], &["go src/b.rs:5"])?;
    assert_members(&root, "chain", &["go src/b.rs:5"], &[])?;
    assert_members(&root, "turn", &[], &["go src/b.rs:5"])?;
    fs::remove_dir_all(&root)?;
    Ok(())
}

const ROUTER: [(&str, &str); 4] = [
    (
        "request.ts",
        "export class Request {\n  param(name: string) { return name }\n}\n",
    ),
    (
        "context.ts",
        "import type { Request } from './request'\nexport class Context {\n  get req(): Request { return null as any }\n}\n",
    ),
    (
        "types.ts",
        "import type { Context } from './context'\nexport type Handler = ((c: Context) => string) | ((c: Context, next: () => void) => void)\nexport interface Route { (path: string, handler: Handler): unknown }\n",
    ),
    (
        "router.ts",
        "import { Context } from './context'\nimport type { Route } from './types'\nexport class Router {\n  get!: Route\n  each!: Route\n}\nexport class Queue {\n  each!: (job: (c: { req: string }) => void) => void\n}\n",
    ),
];

/// `c` is untyped at the call and `Context` is not imported: the module that declares `get` knows
/// its type. A receiver without `get` proves nothing.
#[test]
fn a_callback_parameter_is_typed_where_its_caller_is_declared() -> TestResult {
    let root = support::exclusive_dir("receiver-callback-owner")?;
    write(&root, &ROUTER)?;
    write(
        &root,
        &[(
            "app.ts",
            "import { Router } from './router'\n\
             export function single() { const app = new Router(); app.get('/', (c) => c.req.param('id')) }\n\
             export function fluent() { const app = new Router(); app.get('/', (c) => 1).each('/', (c) => c.req.param('id')) }\n\
             export function foreign(rows: string[]) { rows.map((c) => c.req.param('id')) }\n\
             export function missing() { const app = new Router(); app.walk((c) => c.req.param('id')) }\n",
        )],
    )?;
    for caller in ["single", "fluent"] {
        assert_members(&root, caller, &["param request.ts:2"], &[])?;
    }
    for caller in ["foreign", "missing"] {
        assert_members(&root, caller, &[], &["param"])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// An ambient block hides its own names from the file around it and nothing else.
#[test]
fn an_ambient_block_leaves_the_types_of_its_file_alone() -> TestResult {
    let root = support::exclusive_dir("receiver-ambient-block")?;
    write(&root, &ROUTER)?;
    let body = "export function direct(c: Context) { return c.req.param('id') }\n";
    for (name, block) in [
        (
            "calls",
            "declare module './router' { interface Extra { (text: string): void } }",
        ),
        (
            "alias",
            "declare module './router' { type Context = string }",
        ),
        (
            "other",
            "declare module 'other' { interface Context { x: string } }",
        ),
        (
            "global",
            "declare global { interface Context { x: string } }",
        ),
    ] {
        write(
            &root,
            &[(
                &format!("{name}.ts"),
                &format!(
                    "import {{ Context }} from './context'\n{block}\n{}",
                    body.replace("direct", name)
                ),
            )],
        )?;
        assert_members(
            &root,
            name,
            &["param request.ts:2", "Context context.ts:2"],
            &[&format!("Context {name}.ts")],
        )?;
    }
    // The package itself has no source here: what the file adds to it is the declaration.
    write(
        &root,
        &[(
            "package.ts",
            "import type { Options } from 'http-kit'\ndeclare module 'http-kit' { interface Options { extra: string } }\nexport function own(options: Options) { return options }\n",
        )],
    )?;
    assert_members(&root, "own", &["Options package.ts:2"], &[])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `x instanceof T` types `x` exactly where the test holds.
#[test]
fn a_type_test_types_the_name_it_guards() -> TestResult {
    let root = support::exclusive_dir("receiver-instanceof")?;
    let shapes =
        "export class Disk { halt() {} spin() {} }\nexport class Lamp { halt() {} glow() {} }\n";
    write(&root, &[("shapes.ts", shapes)])?;
    let (disk, lamp) = ("halt shapes.ts:1", "halt shapes.ts:2");
    for (name, body, wanted, unwanted) in [
        (
            "branch",
            "if (x instanceof Lamp) { x.halt() }",
            Some(lamp),
            disk,
        ),
        (
            "chain",
            "return y && x instanceof Lamp && y && x.halt()",
            Some(lamp),
            disk,
        ),
        (
            "ternary",
            "return x instanceof Lamp ? x.halt() : y",
            Some(lamp),
            disk,
        ),
        (
            "early",
            "if (!(x instanceof Lamp) || y) { return }\n  x.halt()",
            Some(lamp),
            disk,
        ),
        (
            "closure",
            "if (x instanceof Lamp) { run(() => x.halt()) }",
            Some(lamp),
            disk,
        ),
        (
            "behind",
            "if (x instanceof Lamp) { run(y) }\n  x.halt()",
            None,
            lamp,
        ),
        (
            "other",
            "if (x instanceof Lamp) { run(y) } else { x.halt() }",
            None,
            lamp,
        ),
        (
            "either",
            "if (x instanceof Lamp || y) { x.halt() }",
            None,
            lamp,
        ),
        (
            "stays",
            "if (!(x instanceof Lamp)) { run(y) }\n  x.halt()",
            None,
            lamp,
        ),
        (
            "written",
            "if (x instanceof Lamp) { x = y; x.halt() }",
            None,
            lamp,
        ),
        (
            "unpacked",
            "if (x instanceof Lamp) { const { a, x } = y; x.halt() }",
            None,
            lamp,
        ),
        (
            "listed",
            "if (x instanceof Lamp) { [x] = y; x.halt() }",
            None,
            lamp,
        ),
        (
            "caught",
            "if (x instanceof Lamp) { try { run(y) } catch (x) { x.halt() } }",
            None,
            lamp,
        ),
        (
            "looped",
            "if (x instanceof Lamp) { for (x of y) { x.halt() } }",
            None,
            lamp,
        ),
        (
            "passed",
            "if (x instanceof Lamp) { run([y, x], { x }); x.halt() }",
            Some(lamp),
            disk,
        ),
        (
            "inner",
            "if (run(x instanceof Lamp)) { x.halt() }",
            None,
            lamp,
        ),
    ] {
        for extension in ["ts", "jsx"] {
            let parameters = if extension == "ts" {
                "x: any, y: any"
            } else {
                "x, y"
            };
            let file = format!("{name}.{extension}");
            let source = format!(
                "import {{ Disk, Lamp }} from './shapes'\nexport function {name}({parameters}) {{\n  {body}\n}}\n"
            );
            write(&root, &[(&file, &source)])?;
            let wanted: Vec<&str> = wanted.into_iter().collect();
            assert_members(&root, name, &wanted, &[unwanted, disk])?;
            fs::remove_file(root.join(&file))?;
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A type test of a field types the field, and what lies behind it, until something on the way to
/// it is written.
#[test]
fn a_type_test_types_the_field_it_guards() -> TestResult {
    let root = support::exclusive_dir("receiver-instanceof-field")?;
    write(
        &root,
        &[(
            "shapes.ts",
            "export class Disk { halt() {} }\nexport class Lamp { bulb: Bulb = new Bulb(); halt() {} }\n\
             export class Bulb { halt() {} }\nexport class Box { item: Disk = new Disk(); #own: any }\n",
        )],
    )?;
    let (disk, lamp, bulb) = ("halt shapes.ts:1", "halt shapes.ts:2", "halt shapes.ts:3");
    for (body, wanted, unwanted) in [
        ("if (x.item instanceof Lamp) { x.item.halt() }", lamp, disk),
        (
            "if (x.item instanceof Lamp) { x.item.bulb.halt() }",
            bulb,
            lamp,
        ),
        (
            "if (!(x.item instanceof Lamp)) { return }\n  x.item.halt()",
            lamp,
            disk,
        ),
        (
            "if (x.item instanceof Lamp) { y() } else { x.item.halt() }",
            disk,
            lamp,
        ),
        (
            "if (x.item instanceof Lamp) { y() }\n  x.item.halt()",
            disk,
            lamp,
        ),
        (
            "if (x.item instanceof Lamp) { x.item = y; x.item.halt() }",
            disk,
            lamp,
        ),
        (
            "if (x.item instanceof Lamp) { x = y; x.item.halt() }",
            disk,
            lamp,
        ),
        ("if (y.item instanceof Lamp) { x.item.halt() }", disk, lamp),
    ] {
        let source = format!(
            "import {{ Box, Disk, Lamp }} from './shapes'\nexport function tested(x: Box, y: any) {{\n  {body}\n}}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        assert_members(&root, "tested", &[wanted], &[unwanted])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A method named by a string is a method, and `this["name"]()` calls it.
#[test]
fn a_method_named_by_a_string_has_callers() -> TestResult {
    let root = support::exclusive_dir("receiver-quoted")?;
    write(
        &root,
        &[(
            "app.ts",
            "export class App {\n  \"~find\"(path: string): string { return path }\n  main() { return this[\"~find\"](\"a\") }\n  other(key: string) { return this[key](\"a\") }\n}\nexport class Decoy { \"~find\"() {} }\n",
        )],
    )?;
    assert_members(&root, "main", &["~find app.ts:2"], &["app.ts:6"])?;
    assert_members(&root, "other", &[], &["~find"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// JavaScript without type syntax: comments and bodies say what a parameter or a result is. Both
/// classes have the same methods, so a bare name decides nothing.
#[test]
fn comments_and_bodies_type_javascript() -> TestResult {
    let root = support::exclusive_dir("receiver-jsdoc")?;
    write(
        &root,
        &[
            (
                "disk.js",
                "export class Disk {
  open() { return this }
  close() { if (this.shut) { return this } this.parts.map((p) => { return p }); return this }
  mixed(value) { if (value) return this.value; return this }
  copy() { return new Lamp(1) }
  child() { return new Lamp().inner }
  /**
   * @return {(Lamp | object)} chain
   */
  light() { return pick() }
  /** @returns {Lamp[]} */
  all() { return pick() }
}
export class Lamp { open() {} close() {} }
export function make() { const disk = new Disk(); disk.setup = 1; return disk }
export function perhaps() { if (dark) return null; return new Lamp() }
export function either() { if (dark) return new Lamp(); return new Disk() }
export function inner() { { const disk = new Disk() } return disk }
",
            ),
            (
                "use.js",
                "/** @typedef {import('./disk.js').Disk} Drive */
import { Disk, make, either, inner } from './disk.js'
class Decoy { open() {} close() {} }
function chained() { const d = new Disk(); d.open().close().open() }
function halved() { new Disk().mixed().open() }
function copied() { new Disk().copy().open() }
function nested() { new Disk().child().open() }
function lit() { new Disk().light().open() }
function listed() { new Disk().all().open() }
function made() { make().open() }
function guarded() { perhaps().open() }
function unsure() { either().open() }
function hidden() { inner().open() }
/** @param {Disk} d */
function named(d) { d.close() }
/** @param {?Drive} [d=null] - the drive */
const aliased = (d) => { d.close() }
/** @param {Lamp} d */
function unimported(d) { d.close() }
/** @param {Disk} d */
function other(e) { e.close() }
/** @param {Disk} d */
function shadowed(d) { list.map((d) => { d.close() }) }
/** @param {Map<string, Disk>} d */
function container(d) { d.close() }
",
            ),
        ],
    )?;
    let disk_open = "open disk.js:2";
    let disk_close = "close disk.js:3";
    let lamp_open = "open disk.js:14";
    let lamp_close = "close disk.js:14";
    for (caller, expected, absent) in [
        ("chained", &[disk_open, disk_close][..], &[lamp_open][..]),
        ("halved", &[], &[disk_open, lamp_open]),
        ("copied", &[lamp_open], &[disk_open]),
        ("nested", &[], &[disk_open, lamp_open]),
        ("lit", &[lamp_open], &[disk_open]),
        ("listed", &[], &[disk_open, lamp_open]),
        ("made", &[disk_open], &[lamp_open]),
        ("guarded", &[lamp_open], &[disk_open]),
        ("unsure", &[], &[disk_open, lamp_open]),
        ("hidden", &[], &[disk_open, lamp_open]),
        ("named", &[disk_close], &[lamp_close]),
        ("aliased", &[disk_close], &[lamp_close]),
        ("unimported", &[lamp_close], &[disk_close]),
        ("other", &[], &[disk_close, lamp_close]),
        ("shadowed", &[], &[disk_close, lamp_close]),
        ("container", &[], &[disk_close, lamp_close]),
    ] {
        assert_members(&root, caller, expected, absent)?;
        assert_members(&root, caller, &[], &["open use.js:3", "close use.js:3"])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A field has the class of the object, parameter or comment that fills it.
#[test]
fn stored_values_type_the_fields_of_javascript() -> TestResult {
    let root = support::exclusive_dir("receiver-fields")?;
    write(
        &root,
        &[
            ("disk.js", "export class Disk { spin() {} }\n"),
            (
                "hold.js",
                "import { Disk } from './disk.js'
class Decoy { spin() {} }
export class Hold {
  /** @type {Disk} */
  front = null
  /** @param {Disk} given @param {string} text */
  constructor(given, text, raw) {
    this.given = given
    this.text = text
    this.raw = raw
    this.late = null
    /** @type {Disk} */
    this.noted = null
    this.both = new Disk()
  }
  init(other) {
    const disk = new Disk()
    this.late = disk
    this.both = new Decoy()
    this.part = disk.part
  }
  byLate() { this.late.spin() }
  byGiven() { this.given.spin() }
  byNoted() { this.noted.spin() }
  byFront() { this.front.spin() }
  byText() { this.text.spin() }
  byRaw() { this.raw.spin() }
  byBoth() { this.both.spin() }
  byPart() { this.part.spin() }
}
",
            ),
        ],
    )?;
    let disk = &["spin disk.js:1"][..];
    let decoy = &["spin hold.js:2", "spin :2"][..];
    for caller in ["byLate", "byGiven", "byNoted", "byFront"] {
        assert_members(&root, caller, disk, decoy)?;
    }
    for caller in ["byText", "byRaw", "byBoth", "byPart"] {
        assert_members(&root, caller, &[], disk)?;
        assert_members(&root, caller, &[], decoy)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `const { disk, turn: go } = host` gives `disk` the type of `host.disk`, and `go()` calls
/// `host.turn`; a name that something else may hold stays unknown.
#[test]
fn names_taken_out_of_an_object_are_its_members() -> TestResult {
    let root = support::exclusive_dir("receiver-parts")?;
    write(
        &root,
        &[
            (
                "lib.ts",
                "export class Disk { spin() {} }
export interface Host { disk: Disk; turn(): void }
export function open(): Host { return null as any }
export const tools = { hone() {} }
export function each() {}
",
            ),
            (
                "use.ts",
                "import * as lib from './lib'
import { Disk, Host, open, tools } from './lib'
class Decoy { spin() {} turn() {} hone() {} each() {} }
const { each } = lib
const { hone: sharpen } = tools
class Own { disk = new Disk(); byThis() { const { disk } = this; disk.spin() } }
function byValue(host: Host) { const { disk } = host; disk.spin() }
function byAlias(host: Host) { const { disk: part } = host; part.spin() }
function byCall() { const { disk } = open(); disk.spin() }
function byParameter({ disk }: Host) { disk.spin() }
function byObject({ disk }: { name: string, disk: Disk }) { disk.spin() }
function callModule() { each() }
function callObject() { sharpen() }
function callMember(host: Host) { const { turn } = host; turn() }
function callParameter({ turn: go }: Host) { go() }
function hidden(host: Host) { const { turn } = host; return [1].map((turn: any) => turn()) }
function rewritten(host: Host) { let { turn } = host; turn = () => {}; turn() }
function defaulted(host: Host) { const { turn = () => {} } = host; turn() }
function foreign() { const { spin, turn } = missing(); spin(); turn() }
function inner(host: Host) { { const { disk } = host } const disk = new Decoy(); disk.spin() }
",
            ),
            (
                "use.js",
                "import { tools } from './lib'
const { hone } = tools
export function plain() { hone() }
",
            ),
        ],
    )?;
    let disk = &["spin lib.ts:1"][..];
    let decoy = &["spin use.ts:3", "spin :3", "turn use.ts:3", "turn :3"][..];
    for caller in [
        "byThis",
        "byValue",
        "byAlias",
        "byCall",
        "byParameter",
        "byObject",
    ] {
        assert_members(&root, caller, disk, decoy)?;
    }
    assert_members(&root, "callModule", &["each lib.ts:5"], &["each use.ts:3"])?;
    for caller in ["callObject", "plain"] {
        assert_members(&root, caller, &["hone lib.ts:4"], &["hone use.ts:3"])?;
    }
    let turn = &["turn lib.ts:2"][..];
    for caller in ["callMember", "callParameter"] {
        assert_members(&root, caller, turn, decoy)?;
    }
    for caller in ["hidden", "rewritten", "defaulted", "foreign"] {
        // Taking `turn` out of the object uses it; the call behind it reaches something else.
        let taken = if caller == "foreign" { &[][..] } else { turn };
        assert_members(&root, caller, taken, decoy)?;
        assert_members(&root, caller, &[], &["spin lib.ts:1"])?;
        let output = support::command(BINARY, &root)
            .args(["show", caller, "-C"])
            .arg(&root)
            .output()?;
        let shown = String::from_utf8(output.stdout)?;
        let mut members = shown.lines().filter(|line| line.contains("> Host.turn "));
        assert!(members.all(|line| line.contains(" uses")), "{shown}");
    }
    assert_members(&root, "inner", &["spin use.ts:3"], disk)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A function without a declared result and a constant of a module lead to what they hold, in
/// JavaScript and in TypeScript; a value that something else may replace stays unknown.
#[test]
fn values_lead_on_from_results_and_constants() -> TestResult {
    let lib = "export class Disk {
  spin() { return this }
  stop() {}
}
export class Bait {
  spin() {}
  stop() {}
}
export const main = new Disk()
export const tools = { disk: new Disk(), bait: new Bait() }
export function kit() { const disk = new Disk().spin(); return { disk, other: new Bait() } }
export function plain() { const disk = new Disk().spin(); return disk }
const hidden = new Disk()
export default hidden
";
    let uses = "import single, { main, tools, kit, plain } from './lib'
import * as lib from './lib'
function local() { const disk = new lib.Disk(); disk.spin(); return { disk } }
const arrow = () => ({ disk: new lib.Disk() })
function byConstant() { main.stop() }
function byDefault() { single.stop() }
function byNamespace() { lib.main.stop() }
function byObject() { tools.disk.stop() }
function byPart() { const { disk } = local(); disk.stop() }
function byResult() { const made = local(); made.disk.stop() }
function byCall() { local().disk.stop() }
function byOther() { const { disk } = kit(); disk.stop() }
function byVariable() { plain().stop() }
function byArrow() { const { disk } = arrow(); disk.stop() }
function byAlias() { const disk = tools.disk; disk.stop() }
function byChain() { new lib.Disk().spin().spin().stop() }
function either(x) { return x ? new lib.Bait() : new lib.Disk() }
function guard(x) { if (x instanceof lib.Disk) { return x } return new lib.Disk() }
function guardAlone(x) { if (x instanceof lib.Disk) return x; return null }
function otherGuard(x) { if (x instanceof lib.Bait) { return x } return new lib.Disk() }
function noMember(x) { if (x instanceof lib.Disk) { return x.bait } return new lib.Disk() }
function negated(x) { if (!(x instanceof lib.Disk)) { return x } return new lib.Disk() }
function widened(x, y) { if (y || x instanceof lib.Disk) { return x } return new lib.Disk() }
function byGuard() { guard(1).stop() }
function byGuardAlone() { guardAlone(1).stop() }
function noOtherGuard() { otherGuard(1).stop() }
function noGuardMember() { noMember(1).stop() }
function noNegated() { negated(1).stop() }
function noWidened() { widened(1).stop() }
function two(x) { if (x) return { disk: new lib.Bait() }; return { disk: new lib.Disk() } }
function spread(rest) { return { disk: new lib.Disk(), ...rest } }
function hides(tools) { return tools.disk }
function inner() { const disk = new lib.Disk(); [1].map((disk) => { return disk }); return { disk } }
function noShadowed() { inner().disk.stop() }
function noEither() { either(1).stop() }
function noTwo() { two(1).disk.stop() }
function noSpread() { spread({}).disk.stop() }
function noHidden() { hides({}).stop() }
function noParameter(main) { main.stop() }
function noInner(disk) { { const disk = lib.main } disk.stop() }
";
    let plain = "export function Reel() { return named(this) }
function named(it) { return it }
Reel.prototype.wind = function () {}
export class Spool { wind() {} }
";
    let plain_uses = "import { Reel } from './lib'
function byConstructor() { new Reel().wind() }
";
    let typed = "export const written: Disk = open()
export function open(): any { return new Bait() }
";
    let typed_uses = "import { written } from './lib'
function declared(): lib.Disk { return new lib.Bait() as any }
function outer() { const f = (x: any): lib.Bait => { return new lib.Bait() }; return new lib.Disk() }
function byAnnotation() { written.stop() }
function byDeclared() { declared().stop() }
function byOuter() { outer().stop() }
";
    for (ending, more, more_uses) in [("js", plain, plain_uses), ("ts", typed, typed_uses)] {
        let root = support::exclusive_dir("receiver-values")?;
        let (lib_name, use_name) = (format!("lib.{ending}"), format!("use.{ending}"));
        let (lib, uses) = (format!("{lib}{more}"), format!("{uses}{more_uses}"));
        write(&root, &[(&lib_name, &lib), (&use_name, &uses)])?;
        let disk = format!("stop {lib_name}:3");
        let bait = format!("stop {lib_name}:7");
        let mut callers = vec![
            "byConstant",
            "byDefault",
            "byNamespace",
            "byObject",
            "byPart",
            "byResult",
            "byCall",
            "byOther",
            "byVariable",
            "byArrow",
            "byAlias",
            "byChain",
            "byGuard",
            "byGuardAlone",
        ];
        if ending == "ts" {
            callers.extend(["byAnnotation", "byDeclared", "byOuter"]);
        } else {
            assert_members(
                &root,
                "byConstructor",
                &["wind lib.js:17"],
                &["wind lib.js:18"],
            )?;
        }
        for caller in callers {
            assert_members(&root, caller, &[&disk], &[&bait, "stop :7"])?;
        }
        for caller in [
            "noEither",
            "noTwo",
            "noOtherGuard",
            "noGuardMember",
            "noNegated",
            "noWidened",
            "noSpread",
            "noHidden",
            "noShadowed",
            "noParameter",
            "noInner",
        ] {
            assert_members(&root, caller, &[], &[&disk, &bait, "stop :3", "stop :7"])?;
        }
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

/// `@overload` states a signature: every way to the function leads to the definition behind it.
#[test]
fn python_overloads_lead_to_the_definition() -> TestResult {
    let root = support::exclusive_dir("receiver-python-overloads")?;
    let lib = "import typing
from typing import overload
@overload
def cut(value: bytes) -> bytes: ...
@typing.overload
def cut(value: str) -> str: ...
def cut(value): return value
class Tool:
    @overload
    def run(self, a: int) -> int: ...
    @overload
    def run(self, a: str) -> str: ...
    def run(self, a): return a
class Other:
    @overload
    def run(self, a: int) -> int: ...
@overload
def stub(value: bytes) -> bytes: ...
@overload
def stub(value: str) -> str: ...
if typing.TYPE_CHECKING:
    def either(): return 1
else:
    def either(): return 2
";
    let uses = "from pk.lib import cut, stub, Tool, Other
import pk.lib
import pk.lib as lib
import space.store
import foreign as other
def by_name(): return cut(1)
def by_path(): return pk.lib.cut(1)
def by_alias(): return lib.cut(1)
def by_member(): return Tool().run(1)
def by_other(): return Other().run(1)
def by_stub(): return stub(1)
def by_space(): return space.store.load(1)
def by_foreign(): return other.store.load(1)
@cut
def decorated(): return 1
";
    write(
        &root,
        &[
            ("pk/__init__.py", ""),
            ("pk/lib.py", lib),
            ("space/store.py", "def load(key): return key\n"),
            ("other/store.py", "def load(key): return key\n"),
            ("use.py", uses),
        ],
    )?;
    let headers = ["cut pk/lib.py:4", "cut pk/lib.py:6", "cut :4", "cut :6"];
    for caller in ["by_name", "by_path", "by_alias", "decorated"] {
        assert_members(&root, caller, &["cut pk/lib.py:7"], &headers)?;
    }
    assert_members(
        &root,
        "by_member",
        &["run pk/lib.py:13"],
        &["lib.py:10", "lib.py:12", "lib.py:16"],
    )?;
    assert_members(&root, "by_other", &["run pk/lib.py:16"], &["lib.py:13"])?;
    assert_members(
        &root,
        "by_stub",
        &["stub pk/lib.py:20"],
        &["stub pk/lib.py:18"],
    )?;
    assert_members(
        &root,
        "by_space",
        &["load space/store.py:1"],
        &["other/store.py"],
    )?;
    assert_members(&root, "by_foreign", &[], &["load"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Svelte runes leave no reference; what is known about the references behind them stays theirs.
#[test]
fn runes_leave_the_references_behind_them_alone() -> TestResult {
    let root = support::exclusive_dir("receiver-runes")?;
    write(
        &root,
        &[
            ("store.js", "export class Store { open() {} }\n"),
            ("Nav.svelte", "<nav></nav>\n"),
            (
                "Page.svelte",
                "<script>
  import { Store } from './store.js'
  import Nav from './Nav.svelte'
  const { children } = $props()
  function start() { return new Store() }
  function first() { return [1].map(() => { function step() {} step() }) }
  function second() { return [1].map(() => { function step() {} step() }) }
  function draw() { children() }
</script>
<Nav />
",
            ),
        ],
    )?;
    assert_members(&root, "start", &["Store store.js:1"], &["Nav"])?;
    assert_members(&root, "draw", &[], &["Store", "Nav"])?;
    let (one, two) = ("step Page.svelte:6", "step Page.svelte:7");
    assert_members(&root, "first", &[one], &[two, "step :7"])?;
    assert_members(&root, "second", &[two], &[one, "step :6"])?;
    assert_members(&root, "Page", &["Nav Nav.svelte:1"], &[])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A function with a prototype is a class: its instances, its supertypes and its own members.
#[test]
fn constructor_functions_are_classes() -> TestResult {
    let root = support::exclusive_dir("receiver-prototype")?;
    write(
        &root,
        &[
            (
                "car.js",
                "function Car() { this.disk = new Disk() }
Car.prototype.drive = function () { this.disk.spin(); this.stop() }
Car.prototype.stop = function () {}
Car.stop = function () {}
function Bike() {}
Bike.prototype = {
  ride: function () { this.ring() },
  ring() {},
}
Object.assign(Bike.prototype, { lock() {} })
function Truck() {}
Truck.prototype = Object.create(Car.prototype)
function Bus() {}
util.inherits(Bus, Car)
function Made() { return new Bike() }
Made.prototype.lose = function () {}
class Disk { spin() {} }
module.exports = { Car, Bike, Truck, Bus, Made }
",
            ),
            (
                "use.js",
                "const { Car, Bike, Truck, Bus, Made } = require('./car')
class Decoy { drive() {} stop() {} ride() {} ring() {} lock() {} lose() {} }
function byVariable() { const car = new Car(); car.drive() }
function byExpression() { new Bike().ride() }
function byMixin() { const bike = new Bike(); bike.lock() }
function byCreate() { const truck = new Truck(); truck.drive() }
function byInherits() { const bus = new Bus(); bus.stop() }
function byItself() { Car.stop() }
function byReturn() { const made = new Made(); made.lose() }
function byAbsent() { new Truck().ride() }
",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        ("byVariable", &["drive car.js:2"][..], &[][..]),
        ("byExpression", &["ride car.js:7"], &[]),
        ("byMixin", &["lock car.js:10"], &[]),
        ("byCreate", &["drive car.js:2"], &[]),
        ("byInherits", &["stop car.js:3"], &["stop car.js:4"]),
        ("byItself", &["stop car.js:4"], &["stop car.js:3"]),
        ("byReturn", &[], &["lose car.js"]),
        ("byAbsent", &[], &["ride car.js"]),
        (
            "Car.drive",
            &["spin car.js:17", "stop car.js:3"],
            &["stop car.js:4"],
        ),
        ("Bike.ride", &["ring car.js:8"], &[]),
    ] {
        assert_members(&root, caller, expected, absent)?;
        assert_members(&root, caller, &[], &["use.js:2"])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `new T().m()` is as certain as `T t = new T(); t.m()`, and the argument count selects.
#[test]
fn a_constructed_receiver_names_its_type() -> TestResult {
    let root = support::exclusive_dir("receiver-constructed")?;
    write(
        &root,
        &[(
            "App.java",
            "class Store {\n  void put(int a) {}\n  void put(int a, int b) {}\n}\nclass App {\n  void main() { new Store().put(1); }\n}\n",
        )],
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "main", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(text.contains("> Store.put :2\n"), "{text}");
    assert!(!text.contains(":3"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Callers in `use.py` with the line of the member `spin` in `pk/core.py` that they reach:
/// 9 of `Disk`, 34 of `Lamp`.
const PYTHON_CALLERS: &[(&str, &str, u32)] = &[
    ("made()", "d = Disk()\n    d.spin()", 9),
    ("chained()", "Disk().clone().spin()", 9),
    ("by_class_method()", "Disk.raw().spin()", 9),
    ("by_static_method()", "Disk.build().spin()", 9),
    ("by_property(b: Box)", "b.disk.twin.spin()", 9),
    ("by_cached(b: Box)", "b.disk.cached.spin()", 9),
    ("optional(b: Box)", "b.maybe.spin()", 9),
    ("each(b: Box)", "for d in b.many: d.spin()", 9),
    ("indexed(b: Box)", "b.many[0].spin()", 9),
    ("by_key(b: Box)", "b.table['x'].spin()", 9),
    (
        "entries(b: Box)",
        "for k, d in b.table.items(): d.spin()",
        9,
    ),
    ("comprehended(b: Box)", "[d.spin() for d in b.many]", 9),
    ("by_argument()", "DiskRepo().get().spin()", 9),
    ("by_parameter(r: Repo[Lamp])", "r.get().spin()", 34),
    ("managed()", "with opened() as d: d.spin()", 9),
    ("entered()", "with Disk() as d: d.spin()", 9),
    ("walrus()", "if (d := pick(1)): d.spin()", 9),
    ("inferred()", "infer().spin()", 9),
    ("unpacked()", "d, l = pair()\n    l.spin()", 34),
    ("generated()", "for d in gen(): d.spin()", 9),
    ("by_variable()", "pk.main_disk.spin()", 9),
    ("by_export()", "Drive().spin()", 9),
    ("checked(x)", "if isinstance(x, Disk): x.spin()", 9),
    (
        "narrowed(x: 'Disk | Lamp')",
        "assert isinstance(x, Lamp)\n    x.spin()",
        34,
    ),
    ("by_type(kind: type[Lamp])", "kind().spin()", 34),
    ("replaced()", "d = Disk()\n    d = Lamp()\n    d.spin()", 34),
    ("starred(*lamps: Lamp)", "for l in lamps: l.spin()", 34),
    ("sorted_first(b: Box)", "sorted(b.many)[0].spin()", 9),
    ("held()", "f = Disk().spin; f()", 9),
    ("described()", "Shelf().slot.spin()", 34),
    ("overloaded()", "build(Lamp, 1).spin()", 34),
    ("by_protocol()", "build(Maker, 1).spin()", 9),
    ("by_context()", "current.get().spin()", 34),
    ("typed_only(l: Hidden)", "l.spin()", 34),
    ("diamond()", "Bottom().turn().spin()", 34),
];

/// The value of a receiver decides which of two members with one name a call reaches.
#[test]
fn python_values_type_the_receiver() -> TestResult {
    let root = support::exclusive_dir("python-values")?;
    let core = r#"from __future__ import annotations
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field
from functools import cached_property
from typing import Any, Callable, Generic, Iterator, Optional, Protocol, TypeVar, Union, overload
T = TypeVar("T")
class Disk:
    def spin(self): ...
    def clone(self) -> Disk: return self
    @classmethod
    def raw(cls): return cls()
    @staticmethod
    def build() -> "Disk": return Disk()
    @property
    def twin(self) -> Disk: return self
    @cached_property
    def cached(self) -> Disk: return self
    def __enter__(self): return self
    def __exit__(self, *a): ...
class Repo(Generic[T]):
    def get(self) -> T: ...
class DiskRepo(Repo[Disk]): ...
@dataclass
class Box:
    disk: Disk
    maybe: Optional[Disk] = None
    many: list[Disk] = field(default_factory=list)
    table: dict[str, Disk] = field(default_factory=dict)
WALL = r"\\"


class Lamp:
    def spin(self): ...
@contextmanager
def opened():
    d = Disk()
    yield d
def pick(flag) -> Union[Disk, None]: ...
def infer(): return Disk()
def pair() -> tuple[Disk, Lamp]: ...
def gen() -> Iterator[Disk]: ...
main_disk = Disk()
current: ContextVar[Lamp] = ContextVar("current")
class Slot:
    def __get__(self, owner, kind) -> Lamp: ...
class Shelf:
    slot = Slot()
class Makes(Protocol[T]):
    @classmethod
    def make(cls) -> T: ...
class Maker:
    @classmethod
    def make(cls) -> Disk: ...
    def spin(self): ...
@overload
def build(kind: Makes[T], size: int) -> T: ...
@overload
def build(kind: Callable[..., T], size: int) -> T: ...
def build(kind: Any, size: int) -> Any: return kind(size)
class Top:
    def turn(self) -> Disk: ...
class Side(Top): ...
class Other(Top):
    def turn(self) -> Lamp: ...
class Bottom(Side, Other): ...
"#;
    let mut uses = String::from(
        "import pk\nfrom typing import TYPE_CHECKING\nfrom pk import Drive\nfrom pk.core import *\n\
         from pk.core import Bottom, Box, Disk, DiskRepo, Lamp, Maker, Repo, Shelf, build, current\n\
         from pk.core import gen, infer, opened, pair, pick\nif TYPE_CHECKING:\n    \
         from pk.core import Lamp as Hidden\nclass Bait:\n    def spin(self): ...\n",
    );
    for (caller, body, _) in PYTHON_CALLERS {
        uses.push_str(&format!("def {caller}:\n    {body}\n"));
    }
    write(
        &root,
        &[
            (
                "pk/__init__.py",
                "from .core import Disk as Drive, main_disk\n",
            ),
            ("pk/core.py", core),
            ("use.py", &uses),
        ],
    )?;
    let mut wrong = Vec::new();
    for (caller, _, line) in PYTHON_CALLERS {
        let name = caller.split('(').next().unwrap_or(caller);
        let mut found = targets(&root, name)?;
        found.retain(|target| target.starts_with("spin "));
        let place = format!("spin pk/core.py:{line}");
        if !matches!(found.as_slice(), [only] if only.trim_end_matches('?') == place) {
            wrong.push(format!("{caller} {line}: {found:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A test parameter is what the nearest fixture of its name gives; `parametrize` replaces it.
#[test]
fn pytest_fixtures_type_the_parameters_of_tests() -> TestResult {
    let root = support::exclusive_dir("python-fixtures")?;
    write(
        &root,
        &[
            (
                "app/core.py",
                "class Disk:\n    def spin(self): ...\nclass Lamp:\n    def spin(self): ...\n",
            ),
            (
                "tests/conftest.py",
                "import pytest\nfrom app.core import Disk, Lamp\n@pytest.fixture\ndef thing():\n    \
                 yield Disk()\n@pytest.fixture(name=\"light\")\ndef make_light() -> Lamp: ...\n",
            ),
            (
                "tests/inner/conftest.py",
                "import pytest\nfrom app.core import Lamp\n@pytest.fixture\ndef thing(thing):\n    \
                 thing.spin()\n    return Lamp()\n",
            ),
            (
                "tests/test_outer.py",
                "import pytest\nfrom app.core import Lamp\ndef test_outer(thing):\n    thing.spin()\n\
                 def test_named(light):\n    light.spin()\n\
                 @pytest.mark.parametrize(\"thing\", [Lamp()])\ndef test_given(thing):\n    \
                 thing.spin()\ndef plain(thing):\n    thing.spin()\nclass TestOwn:\n    \
                 @pytest.fixture\n    def thing(self): return Lamp()\n    \
                 def test_own(self, thing):\n        thing.spin()\n",
            ),
            (
                "tests/inner/test_inner.py",
                "import pytest\ndef test_inner(thing):\n    thing.spin()\n\
                 @pytest.mark.usefixtures(\"thing\")\ndef test_marked(tmp_path): ...\n",
            ),
        ],
    )?;
    let (disk, lamp) = ("spin app/core.py:2", "spin app/core.py:4");
    assert_members(&root, "test_outer", &[disk], &[lamp])?;
    assert_members(&root, "test_named", &[lamp], &[disk])?;
    assert_members(&root, "test_inner", &[lamp], &[disk])?;
    assert_members(&root, "test_own", &[lamp], &[disk])?;
    assert_members(&root, "tests/inner/conftest.py:4", &[disk], &[lamp])?;
    for unknown in ["test_given", "plain"] {
        assert_members(&root, unknown, &[], &[disk, lamp])?;
    }
    // The tests that a fixture runs for are its callers.
    let (outer, inner, own) = (
        "thing tests/conftest.py:4",
        "thing tests/inner/conftest.py:4",
        "thing tests/test_outer.py",
    );
    assert_members(&root, "test_outer", &[outer], &[inner, own])?;
    assert_members(&root, "test_inner", &[inner], &[outer, own])?;
    assert_members(&root, "test_marked", &[inner], &[outer, own])?;
    assert_members(&root, "tests/inner/conftest.py:4", &[outer], &[inner, own])?;
    assert_members(&root, "test_own", &[own], &["conftest"])?;
    assert_members(&root, "test_named", &["make_light"], &["thing"])?;
    for unknown in ["test_given", "plain"] {
        assert_members(&root, unknown, &[], &["thing"])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What `next`, `max`, `dict` and `defaultdict` make is an item, a mapping or a default, never
/// the value they were given.
#[test]
fn python_builtins_give_items_and_mappings() -> TestResult {
    let root = support::exclusive_dir("python-builtins")?;
    write(
        &root,
        &[(
            "app.py",
            "from collections import defaultdict\nclass Disk:\n    def pop(self, key): ...\n    \
             def read(self): ...\nclass Shelf:\n    def __iter__(self): return iter([Disk()])\n    \
             def pop(self, key): ...\n    def read(self): ...\n\
             def by_next(shelf: Shelf):\n    disk = next((d for d in shelf), None)\n    disk.read()\n\
             def by_iterator(shelf: Shelf):\n    next(iter(shelf), None).read()\n\
             def by_largest(disks: list[Disk]):\n    max(disks, key=len).read()\n\
             def by_larger(one: Disk, other: Shelf):\n    max(one, other).read()\n\
             def by_factory():\n    disks = defaultdict(Disk)\n    disks.pop('a')\n    disks['a'].read()\n\
             def by_copy(shelf: Shelf):\n    dict(shelf).pop('a')\n\
             def by_pairs():\n    dict([('a', Disk())])['a'].read()\n",
        )],
    )?;
    let (disk, shelf) = ("read app.py:4", "read app.py:8");
    let pops = ["pop app.py:3", "pop app.py:7"];
    for name in ["by_next", "by_iterator", "by_largest", "by_pairs"] {
        assert_members(&root, name, &[disk], &[shelf])?;
    }
    assert_members(&root, "by_larger", &[disk, shelf], &[])?;
    assert_members(&root, "by_factory", &[disk], &pops)?;
    assert_members(&root, "by_copy", &[], &pops)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A project inside the root imports from its own directory or `src`, never a module of the
/// standard library or one of a package around it.
#[test]
fn python_imports_start_at_the_project_inside_the_root() -> TestResult {
    let root = support::exclusive_dir("python-inner-project")?;
    write(
        &root,
        &[
            ("shop/store/db.py", "def load(): ...\n"),
            ("shop/src/api/__init__.py", "def serve(): ...\n"),
            ("shop/logging.py", "def load(): ...\n"),
            ("shop/kit/__init__.py", ""),
            ("shop/kit/redis.py", "def load(): ...\n"),
            (
                "shop/kit/use.py",
                "import redis\ndef outside(): redis.load()\n",
            ),
            ("other/store/db.py", "def load(): ...\n"),
            (
                "shop/tests/test_db.py",
                "import logging\nimport store.db as db\nfrom store.db import load\nfrom api import serve\n\
                 def direct(): load()\ndef aliased(): db.load()\ndef started(): serve()\n\
                 def standard(): logging.load()\n",
            ),
        ],
    )?;
    let load = "load shop/store/db.py:1";
    assert_members(&root, "direct", &[load], &["other/", "logging"])?;
    assert_members(&root, "aliased", &[load], &["other/", "logging"])?;
    assert_members(&root, "started", &["serve shop/src/api/__init__.py:1"], &[])?;
    assert_members(&root, "standard", &[], &["load "])?;
    assert_members(&root, "outside", &[], &["load "])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A function that is only named has a use, so `audit` never calls it dead; the unused one
/// next to it stays there. A name that a parameter hides is no use.
#[test]
fn python_names_in_any_position_are_uses() -> TestResult {
    let root = support::exclusive_dir("python-names")?;
    write(
        &root,
        &[(
            "a.py",
            "def _paired(x): return x\ndef _tabled(x): return x\ndef _printed(x): return x\n\
             def _unused(x): return x\ndef _hidden(x): return x\n\
             def second(): return (_paired, 3)\nTABLE = [(404, _tabled, {})]\n\
             def shown(): return f\"{_printed}\"\ndef other(_hidden): return (_hidden, 1)\n\
             print(second, shown, other, TABLE)\n",
        )],
    )?;
    let output = support::command(BINARY, &root)
        .args(["audit", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    for used in ["_paired", "_tabled", "_printed"] {
        assert!(!text.contains(used), "{used} is dead: {text}");
    }
    for unused in ["_unused", "_hidden"] {
        assert!(text.contains(unused), "{unused} is missing: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A call through a contract is a use of the declared member and may run every override;
/// `super()` never falls back to the class itself.
#[test]
fn python_contracts_and_super_name_the_declared_member() -> TestResult {
    let root = support::exclusive_dir("python-contracts")?;
    write(
        &root,
        &[(
            "a.py",
            "from abc import ABC, abstractmethod\nimport click\nclass Port(ABC):\n    @abstractmethod\n    \
             def send(self, data): ...\nclass Wire(Port):\n    def send(self, data): return data\n\
             class Group(click.Group):\n    def command(self):\n        def wrap(f):\n            \
             return super(Group, self).command()(f)\n        return wrap\n\
             class Loud(Wire):\n    def send(self, data): return super(Loud, self).send(data)\n\
             def push(port: Port): port.send(1)\n",
        )],
    )?;
    assert_members(&root, "push", &["send a.py:5", "send a.py:7"], &[])?;
    assert_members(&root, "Group.command.wrap", &[], &["command "])?;
    assert_members(&root, "Loud.send", &["send :7"], &["send :5"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The written result of a function types the parameters of the function it returns; the header
/// of a generic function hides only its own type parameters.
#[test]
fn a_returned_function_learns_its_parameters_from_the_declared_result() -> TestResult {
    let root = support::exclusive_dir("typescript-returned")?;
    write(
        &root,
        &[
            (
                "t.ts",
                "export class Ctx { go(): void {} }\nexport class Decoy { go(): void {} }\n\
                 export type Handler<E> = (c: Ctx, next: () => void) => E\n\
                 export type Shadow<Ctx> = (c: Ctx, next: () => void) => void\n",
            ),
            (
                "use.ts",
                "import type { Ctx, Decoy, Handler, Shadow } from './t'\n\
                 export const arrow = (o: string): Handler<string> => async (c, next) => c.go()\n\
                 export const named = (o: string): Handler<string> => async function n(c, next) { c.go() }\n\
                 export const written = (): ((c: Ctx) => void) => (c) => c.go()\n\
                 export class Box { made(): Handler<string> { return (c) => c.go() } }\n\
                 export const shadowed = (o: string): Shadow<string> => (c, next) => c.go()\n\
                 export const wide = <V extends { out: string }, // the \"value\"\n  \
                 W extends { value: string } = { value: string }>(o: V, c: Ctx) => { c.go() }\n\
                 export const own = <Ctx extends { go(): void }>(o: string, c: Ctx) => { c.go() }\n",
            ),
        ],
    )?;
    for caller in ["arrow", "named", "Box.made", "wide"] {
        assert_members(&root, caller, &["go t.ts:1"], &["go t.ts:2", "go :2"])?;
    }
    for caller in ["shadowed", "own"] {
        assert_members(&root, caller, &[], &["go "])?;
    }
    let output = support::command(BINARY, &root)
        .args(["show", "wide", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("{ value: string } = { value: string }>(o: V, c: Ctx) =>"),
        "{text}"
    );
    assert!(!text.contains("the \"value\""), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A field whose interface declares a call gives what every call signature agrees on; a type
/// parameter stands for the argument written at the field.
#[test]
fn a_called_field_gives_the_result_of_its_interface() -> TestResult {
    let root = support::exclusive_dir("typescript-called-field")?;
    write(
        &root,
        &[
            (
                "t.ts",
                "export interface Route<T> { <R extends object>(path: string, handler: R): T; (path: string): T }\n\
                 export interface Make<A, B> { (key: string): B }\n\
                 export interface Fixed { (key: string): User }\n\
                 export interface Mixed { (key: string): User; (key: number): Decoy }\n\
                 export interface Built { new (key: string): User }\n\
                 export class User { run(): void {} }\n\
                 export class Decoy { run(): void {} }\n\
                 export class App {\n  get: Route<this>; make: Make<Decoy, User>; fixed: Fixed\n  \
                 mixed: Mixed; built: Built; other: Make<User, Error>\n  run(): void {}\n}\n",
            ),
            (
                "app.ts",
                "import type { App as Shape } from './t'\n\
                 export const App = (() => class {})() as unknown as { new (): Shape }\n\
                 export type App = Shape\n",
            ),
            (
                "use.ts",
                "import type { App } from './t'\nimport { App as Made } from './app'\n\
                 export function chained(a: App) { a.get('/', {}).get('/').run() }\n\
                 export function kept(a: App) { const next = a.get('/'); next.run() }\n\
                 export function second(a: App) { a.make('x').run() }\n\
                 export function plain(a: App) { a.fixed('x').run() }\n\
                 export function constructed() { const next = new Made().get('/'); next.run() }\n\
                 export function mixed(a: App) { a.mixed('x').run() }\n\
                 export function built(a: App) { a.built('x').run() }\n\
                 export function outside(a: App) { a.other('x').run() }\n",
            ),
        ],
    )?;
    for caller in ["chained", "kept", "constructed"] {
        assert_members(
            &root,
            caller,
            &["run t.ts:11"],
            &["run t.ts:6", "run t.ts:7"],
        )?;
    }
    for caller in ["second", "plain"] {
        assert_members(
            &root,
            caller,
            &["run t.ts:6"],
            &["run t.ts:11", "run t.ts:7"],
        )?;
    }
    for caller in ["mixed", "built", "outside"] {
        assert_members(&root, caller, &[], &["run "])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Aliases with arguments, object types and nested patterns say as much as a plain name.
#[test]
fn everyday_types_are_followed_to_the_type_they_name() -> TestResult {
    let root = support::exclusive_dir("receiver-everyday")?;
    write(
        &root,
        &[(
            "hall.ts",
            "export class Row { go() {} }\nexport class Decoy { go() {} }\nexport interface Bus<T extends object> { go(): void }\n\
             export type Maybe<T> = null | undefined | T\nexport type Many<T> = T[]\nexport type Either<T> = T | Foreign\n\
             export type Wire = Bus<{ close: () => void }>\nexport class Side { row!: Row }\n\
             export type Hall = { row: Row; side?: Side; maybe: Maybe<Row>\n  many: Many<Row>; wire: Wire, open(): void } & { deep: { row: Row } }\n\
             export type Split = { kind: 1; row: Row } | { kind: 2; row: Decoy }\n\
             export const wire = make() as Wire\nexport const many: Many<Row> = make()\n\
             export class Box { constructor(readonly row: Row) {}\n  boxed() { this.row.go() } }\n",
        )],
    )?;
    let (row, decoy, bus) = ("go hall.ts:1", "go hall.ts:2", "go hall.ts:3");
    let taken = |parameters: &str, body: &str| {
        format!(
            "import {{ Row, Decoy, wire, many }} from \"./hall\"\n\
             import type {{ Hall, Side, Maybe, Many, Either, Wire, Split }} from \"./hall\"\n\
             export function taken({parameters}) {{\n  {body}\n}}\n"
        )
    };
    let hall = "x: Hall, n: number";
    for (parameters, body, wanted, unwanted) in [
        (hall, "x.row.go()", row, decoy),
        (hall, "x.side?.row.go()", row, decoy),
        (hall, "x.maybe?.go()", row, decoy),
        (hall, "x.many[0].go()", row, decoy),
        (hall, "x.wire.go()", bus, row),
        (hall, "x.deep.row.go()", row, decoy),
        (hall, "const { deep: { row } } = x; row.go()", row, decoy),
        (hall, "const { side: { row: r } } = x; r.go()", row, decoy),
        ("{ side: { row } }: Hall", "row.go()", row, decoy),
        ("x: Maybe<Row>", "if (x) x.go()", row, decoy),
        ("x: Many<Row>", "for (const r of x) r.go()", row, decoy),
        ("x: { row: Row }", "x.row.go()", row, decoy),
        ("x: { row: Row }[]", "x[0].row.go()", row, decoy),
        ("x: Readonly<Row>", "x.go()", row, decoy),
        (hall, "wire.go()", bus, row),
        (hall, "many[0].go()", row, decoy),
        (hall, "const r = n ? new Row() : null; r?.go()", row, decoy),
        (hall, "(n ? x.row : new Row()).go()", row, decoy),
        (hall, "const r = (x.row ??= new Row()); r.go()", row, decoy),
        (hall, "(x.maybe ??= new Row()).go()", row, decoy),
        (
            "x: Set<Row>",
            "const y = new Set(x); for (const r of y) r.go()",
            row,
            decoy,
        ),
        (
            "x: string | Row",
            "const r = typeof x === \"string\" ? new Row() : x; r.go()",
            row,
            decoy,
        ),
    ] {
        write(&root, &[("use.ts", &taken(parameters, body))])?;
        assert_members(&root, "taken", &[wanted], &[unwanted])
            .map_err(|error| format!("{parameters}: {body}: {error}"))?;
    }
    assert_members(&root, "boxed", &[row], &[decoy])?;
    for (parameters, body) in [
        // Another library may own one arm, or the name stands for something else here.
        ("x: Either<Row>", "x.go()"),
        ("x: Split", "x.row.go()"),
        (hall, "x.deep.go()"),
        (hall, "x.open.go()"),
        (hall, "x.many.go()"),
        (hall, "const { side: { row } = other } = x; row.go()"),
        (
            hall,
            "const run = ({ side: { row } }: Hall) => row; row.go()",
        ),
        (hall, "(n ? x.row : n).go()"),
        ("x: Maybe<Foreign>", "x.go()"),
    ] {
        write(&root, &[("use.ts", &taken(parameters, body))])?;
        assert_members(&root, "taken", &[], &[row, decoy, bus])
            .map_err(|error| format!("{parameters}: {body}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A namespace that a file passes on leads to the module behind it.
#[test]
fn a_passed_on_namespace_leads_to_its_module() -> TestResult {
    let root = support::exclusive_dir("receiver-namespaces")?;
    write(
        &root,
        &[
            (
                "parts.ts",
                "export const NAME = 'n'\nexport type NAME = typeof NAME\n\
                 export interface Elem { go(): void }\nexport function make(): Elem { return null! }\n",
            ),
            (
                "decoy.ts",
                "export const NAME = 1\nexport interface Elem { go(): void }\nexport function make() {}\n",
            ),
            (
                "kinds.ts",
                "export * as Kind from './parts'\nexport type Kind = string\n",
            ),
            (
                "index.ts",
                "export { Kind } from './kinds'\nexport * from './tree'\n",
            ),
            (
                "tree.ts",
                "import type * as ast from './parts'\nexport type { ast }\nexport type { ast as tree }\n",
            ),
        ],
    )?;
    let (value, named) = ("NAME parts.ts:1", "NAME parts.ts:2");
    let (go, make) = ("go parts.ts:3", "make parts.ts:4");
    for (body, wanted) in [
        ("return Kind.NAME", value),
        ("return k === Kind.NAME", value),
        ("switch (k) { case Kind.NAME: return 1 }", value),
        ("return { [Kind.NAME]: 1 }", value),
        ("const x: Kind.NAME = k", named),
        ("Kind.make()", make),
        ("Kind.make().go()", go),
        ("const x: ast.Elem = k; x.go()", go),
        ("const x: tree.Elem = k; x.go()", go),
    ] {
        let source = format!(
            "import {{ Kind, ast, tree }} from './index'\nexport function taken(k: any) {{\n  {body}\n}}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        let other = if wanted == value { named } else { value };
        assert_members(&root, "taken", &[wanted], &[other, "decoy.ts"])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    for source in [
        "import { Kind } from './index'\nexport function taken(Kind: any) { return 1 === Kind.NAME }\n",
        "import { Kind } from './index'\nexport function taken() { return 1 === Kind.gone }\n",
        "import { lost } from './index'\nexport function taken() { return 1 === lost.NAME }\n",
    ] {
        write(&root, &[("use.ts", source)])?;
        assert_members(&root, "taken", &[], &["NAME", "decoy.ts"])
            .map_err(|error| format!("{source}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `declare const api: Api` is a symbol of its type, `open: typeof open` holds the function.
#[test]
fn ambient_constants_and_held_functions_are_followed() -> TestResult {
    let root = support::exclusive_dir("receiver-ambient")?;
    write(
        &root,
        &[(
            "api.d.ts",
            "export function open(): Row\nexport function shut(): void\nexport interface Row { go(): void }\n\
             export class Fault { fix(): void }\n\
             export interface Api { row: Row; copy(): Api; open: typeof open; shut: typeof shut; Fault: typeof Fault; odd: typeof Gone.shut }\n\
             declare const api: Api\nexport declare let host: Api\nexport default api\n",
        )],
    )?;
    let near = "import type { Row } from './api'\nclass Decoy { go() {} shut() {} open() {} fix() {} }\n\
                declare var row: Row\nconst built: Decoy = make()\n";
    let (go, decoy) = ("go api.d.ts:3", "use.ts:3");
    for (body, wanted) in [
        ("api.row.go()", go),
        ("host.row.go()", go),
        ("api.copy().row.go()", go),
        ("row.go()", go),
        ("api.shut()", "shut api.d.ts:2"),
        ("api.open().go()", go),
        ("const r = api.open(); r.go()", go),
        ("new api.Fault()", "Fault api.d.ts:4"),
        ("return api.Fault", "Fault api.d.ts:4"),
    ] {
        let source = format!(
            "import api, {{ host }} from './api'\n{near}export function taken() {{\n  {body}\n}}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        assert_members(&root, "taken", &[wanted], &[decoy])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    for body in [
        "api.odd()",
        "const api = other(); api.shut()",
        "for (const host of n) host.shut()",
    ] {
        let source = format!(
            "import api, {{ host }} from './api'\n{near}export function taken(n: any) {{\n  {body}\n}}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        assert_members(&root, "taken", &[], &["shut api.d.ts"])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `disk: Store = new Disk()` may hold any other store later, a constant never does.
#[test]
fn a_written_type_wins_where_the_value_may_change() -> TestResult {
    let root = support::exclusive_dir("receiver-assignable")?;
    let types = "export interface Store { open(): void }\nexport class Disk implements Store { open() {} }\n\
                 export class Net implements Store { open() {} }\nexport function pick(): Disk { return new Disk() }\n\
                 export class Host { kept: Store = new Disk(); either: Store | null = new Disk(); readonly fixed: Store = new Disk(); own: Disk = new Disk(); loose: any = new Disk() }\n";
    write(&root, &[("store.ts", types)])?;
    let (store, disk, net) = ("open store.ts:1", "open store.ts:2", "open store.ts:3");
    for (body, wanted, unwanted) in [
        ("h.kept.open()", &[store, disk, net][..], &[][..]),
        ("h.either?.open()", &[store, disk, net], &[]),
        ("h.fixed.open()", &[disk], &[store, net]),
        ("h.own.open()", &[disk], &[store, net]),
        ("h.loose.open()", &[disk], &[store, net]),
        (
            "let s: Store = new Disk(); s.open()",
            &[store, disk, net],
            &[],
        ),
        (
            "const s: Store = new Disk(); s.open()",
            &[disk],
            &[store, net],
        ),
        (
            "const s: Store = pick(); s.open()",
            &[store, disk, net],
            &[],
        ),
        ("const s = pick(); s.open()", &[disk], &[store, net]),
        (
            "let s: unknown = new Disk(); s.open()",
            &[disk],
            &[store, net],
        ),
    ] {
        let source = format!(
            "import {{ Host, Store, Disk, pick }} from './store'\nexport function taken(h: Host) {{\n  {body}\n}}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        assert_members(&root, "taken", wanted, unwanted)
            .map_err(|error| format!("{body}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What comes out of a container has the type the container holds, never one of its own members.
#[test]
fn a_container_gives_the_type_it_holds() -> TestResult {
    let root = support::exclusive_dir("receiver-containers")?;
    write(
        &root,
        &[(
            "hall.ts",
            "export class Row { go() {} }\nexport class Decoy { go() {} }\nexport type Rows = Map<string, Row>\n\
             export class Hall {\n  rows: Row[] = []\n  byName = new Map<string, Row>()\n  shelf: Record<string, Row[]> = {}\n  pairs: [Decoy, Row][] = []\n  named: Rows = new Map()\n  item: unknown\n\
             \u{20} list(): Row[] { return this.rows }\n}\n",
        )],
    )?;
    let (row, decoy) = ("go hall.ts:1", "go hall.ts:2");
    for (body, wanted, unwanted) in [
        ("x.rows[0].go()", row, decoy),
        ("const r = x.rows[n]; r.go()", row, decoy),
        ("x.byName.get(n)!.go()", row, decoy),
        ("x.shelf[n][0].go()", row, decoy),
        ("x.named.get(n)?.go()", row, decoy),
        ("x.list().filter((r) => r)[0].go()", row, decoy),
        ("x.rows.forEach((r) => r.go())", row, decoy),
        ("for (const [name, r] of x.byName) r.go()", row, decoy),
        ("for (const [d, r] of x.pairs) { r.go() }", row, decoy),
        ("for (const [d, r] of x.pairs) { d.go() }", decoy, row),
        (
            "for (const r of Object.values(x.shelf)) r[0].go()",
            row,
            decoy,
        ),
        (
            "const all = [...x.byName.values()]; all[1].go()",
            row,
            decoy,
        ),
        ("(x.item as Row).go()", row, decoy),
        (
            "const r = x.byName.get(n) || (n as Decoy); r.go()",
            decoy,
            "other",
        ),
        ("const r = n ? x.byName.get(n)! : null; r.go()", row, decoy),
        (
            "const r = x.byName.get(n) as Row | undefined; r.go()",
            row,
            decoy,
        ),
        ("(x.item as Decoy[])[0].go()", decoy, row),
    ] {
        write(&root, &[("use.ts", &container_use(body))])?;
        assert_members(&root, "taken", &[wanted], &[unwanted])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    for body in [
        "x.rows.go()",
        "x.byName.go()",
        "for (const [name, r] of x.byName) name.go()",
        "for (const [name, r] of x.byName) {}\n  r.go()",
        "(x.rows[0] as any).go()",
        "(x.rows[0] as Foreign).go()",
        "x.rows.map((r) => 1)[0].go()",
        "const r = x.byName.get(n) || n; r.go()",
        "x.byName.forEach((r, name) => name.go())",
    ] {
        write(&root, &[("use.ts", &container_use(body))])?;
        assert_members(&root, "taken", &[], &["go hall.ts"])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    // A class of the project named like the standard one holds what its own methods say.
    write(
        &root,
        &[(
            "use.ts",
            "import { Row, Decoy } from './hall'\nclass Map<K, V> { get(name: string): Decoy { throw 1 } }\n\
             export function taken(x: Map<string, Row>) { x.get('a').go() }\n",
        )],
    )?;
    assert_members(&root, "taken", &[decoy], &[row])?;
    for import in ["{ Set }", "{ OrderedSet as Set }", "Set"] {
        let source = format!(
            "import {import} from 'elsewhere'\nimport {{ Row }} from './hall'\n\
             export function taken(x: Set<Row>) {{ for (const r of x) r.go() }}\n"
        );
        write(&root, &[("use.ts", &source)])?;
        assert_members(&root, "taken", &[], &["go hall.ts"])
            .map_err(|error| format!("{import}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn container_use(body: &str) -> String {
    format!(
        "import {{ Hall, Row, Decoy }} from './hall'\nexport function taken(x: Hall, n: any) {{\n  {body}\n}}\n"
    )
}

/// A method that is bound, tested, replaced or taken out of an object is used there.
#[test]
fn a_method_read_as_a_value_is_used() -> TestResult {
    let root = support::exclusive_dir("receiver-method-reads")?;
    write(
        &root,
        &[(
            "hall.ts",
            "export class Side { halt() {} }\nexport class Hall { side: Side = new Side(); any: any\n  open() {}\n  shut() {}\n}\n\
             export class Decoy { open() {} halt() {} }\nexport class Low extends Hall {}\n",
        )],
    )?;
    let (open, halt) = ("open hall.ts:3", "halt hall.ts:1");
    for (source, wanted) in [
        ("function taken(x: Hall) { return x.open.bind(x) }", open),
        ("function taken(x: Hall) { x.side.halt.call(x) }", halt),
        (
            "function taken(x: Hall) { return typeof x.open === 'function' }",
            open,
        ),
        ("function taken(x: Hall) { x.open = () => {} }", open),
        ("function taken(x: any) { Low.prototype.open = x }", open),
        (
            "function taken(x: Hall) { const { side: { halt } } = x }",
            halt,
        ),
        (
            "function taken(n: number, { open: a }: Readonly<Hall>) {}",
            open,
        ),
        ("function taken({ side: { halt } }: Hall) {}", halt),
        ("function taken(x: any) { return (x as Hall).open }", open),
        (
            "function taken(x: any) { const y = (x as Hall).open || x }",
            open,
        ),
        ("function taken(x: Hall | Low) { const y = x.open }", open),
        ("function taken(x: Parameters<Hall['open']>) {}", open),
        (
            "function taken(): Hall { return { open: async () => {} } }",
            open,
        ),
        ("function taken(): Hall { return { open: noop } }", open),
        (
            "async function taken(): Promise<Hall> { return { open: noop } }",
            open,
        ),
    ] {
        write(&root, &[("use.ts", &method_read(source))])?;
        assert_members(&root, "taken", &[wanted], &["hall.ts:6"])
            .map_err(|error| format!("{source}: {error}"))?;
    }
    for source in [
        "function taken(x: Hall) { x.any.open.bind(x) }",
        "function taken(x: any) { const { open } = x; return typeof x.halt }",
        "function taken({ open }: Foreign) { return { open } }",
        "function taken(x: Hall, open: any) { return call({ open }) }",
        "function taken(x: Hall) { x.open == null }",
        "function taken(): Foreign { return { open: noop } }",
        "function taken(): Hall { return each(() => { return { open: noop } }) }",
        "function taken(): Hall { return { side: { open: noop } } }",
        "function taken(): Hall { return { open: null } }",
    ] {
        write(&root, &[("use.ts", &method_read(source))])?;
        assert_members(&root, "taken", &[], &["open hall.ts", "halt hall.ts"])
            .map_err(|error| format!("{source}: {error}"))?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn method_read(source: &str) -> String {
    format!("import {{ Hall, Low }} from './hall'\nexport {source}\n")
}

/// Checks bodies of `taken` against the members they reach and never reach.
fn assert_bodies(root: &Path, head: &str, cases: &[(&str, &[&str], &[&str])]) -> TestResult {
    for &(body, expected, absent) in cases {
        write(root, &[("use.ts", &format!("{head}\n{body}\n"))])?;
        assert_members(root, "taken", expected, absent)
            .map_err(|error| format!("{body}: {error}"))?;
    }
    Ok(())
}

/// A tested union keeps the alternatives that the test leaves, in the branch, in the other one and
/// behind it.
#[test]
fn a_test_leaves_some_alternatives_of_a_union() -> TestResult {
    let root = support::exclusive_dir("receiver-narrowing")?;
    write(
        &root,
        &[
            (
                "units.ts",
                "export class Disk { halt() {} }\nexport class Lamp { halt() {} }\nexport class Tape { halt() {} }\n\
                 export type Unit = Disk | Lamp | Tape\n\
                 export function isDisk(x: unknown): x is Disk { return true }\n\
                 export function isPlain(x: unknown): boolean { return true }\n\
                 export function assertDisk(x: unknown): asserts x is Disk {}\n\
                 export function ensurePlain(x: unknown): void {}\n",
            ),
            (
                "events.ts",
                "export const Half = 'half'\nexport type HalfType = 'half'\n\
                 export interface Open { kind: 'open'; go(): void }\n\
                 export interface Shut { kind: 'shut' | 'gone'; go(): void }\n\
                 export interface Tilt { kind: HalfType; go(): void }\n\
                 export type Move = Open | Shut | Tilt\n",
            ),
        ],
    )?;
    let head = "import { Disk, Lamp, Unit, isDisk, isPlain, assertDisk, ensurePlain } from './units'\n\
                import * as events from './events'\nimport type { Move } from './events'";
    let (disk, lamp, tape) = ("halt units.ts:1", "halt units.ts:2", "halt units.ts:3");
    let (open, shut, tilt) = ("go events.ts:3", "go events.ts:4", "go events.ts:5");
    let all: &[&str] = &["units.ts:1?", "units.ts:2?", "units.ts:3?"];
    assert_bodies(
        &root,
        head,
        &[
            (
                "function taken(x: Unit) { if (isDisk(x)) x.halt() }",
                &[disk],
                &[lamp, tape, "?"],
            ),
            (
                "function taken(x: Unit) { if (!isDisk(x)) return; x.halt() }",
                &[disk],
                &[lamp, tape],
            ),
            (
                "function taken(x: Unit) { if (isDisk(x)) return; x.halt() }",
                &[lamp, tape],
                &[disk],
            ),
            (
                "function taken(x: Unit) { assertDisk(x); x.halt() }",
                &[disk],
                &[lamp, tape],
            ),
            (
                "function taken(x: Unit) { return isDisk(x) ? 1 : x.halt() }",
                &[lamp, tape],
                &[disk],
            ),
            (
                "function taken(x: Unit) { if (x instanceof Disk || x instanceof Lamp) x.halt() }",
                &[disk, lamp],
                &[tape],
            ),
            (
                "function taken(x: Unit) { if (x instanceof Disk) return; else x.halt() }",
                &[lamp, tape],
                &[disk],
            ),
            // Nothing is proven by a plain function, one side of `||` or a test of another name.
            (
                "function taken(x: Unit) { if (isPlain(x)) x.halt() }",
                all,
                &[],
            ),
            (
                "function taken(x: Unit) { ensurePlain(x); x.halt() }",
                all,
                &[],
            ),
            (
                "function taken(x: Unit, y: any) { if (isDisk(x) || y) x.halt() }",
                all,
                &[],
            ),
            (
                "function taken(x: Unit, y: any) { if (isDisk(y)) x.halt() }",
                all,
                &[],
            ),
            (
                "function taken(x: Unit) { if (isDisk(x)) { } x.halt() }",
                all,
                &[],
            ),
            (
                "function taken(e: Move) { if (e.kind === 'open') e.go() }",
                &[open],
                &[shut, tilt, "?"],
            ),
            (
                "function taken(e: Move) { if (e.kind !== 'open') e.go() }",
                &[shut, tilt],
                &[open],
            ),
            (
                "function taken(e: Move) { if (e.kind === events.Half) e.go() }",
                &[tilt],
                &[open, shut],
            ),
            // `shut` can still be `gone`.
            (
                "function taken(e: Move) { if (e.kind !== 'gone') e.go() }",
                &[open, shut, tilt],
                &[],
            ),
            (
                "function taken(e: Move) { switch (e.kind) { case 'open': e.go(); break; default: } }",
                &[open],
                &[shut, tilt],
            ),
            (
                "function taken(e: Move) { switch (e.kind) { case 'open': case 'half': e.go() } }",
                &[open, tilt],
                &[shut],
            ),
            (
                "function taken(e: Move) { switch (e.kind) { case 'open': return; default: e.go() } }",
                &[shut, tilt],
                &[open],
            ),
            (
                "function taken(e: Move, y: any) { switch (e.kind) { case y: e.go() } }",
                &[open, shut, tilt],
                &[],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Two names of one namespace are not two values: `Kind.DiskType` is the type of `Kind.Disk`.
#[test]
fn a_named_literal_is_compared_by_its_value() -> TestResult {
    let root = support::exclusive_dir("receiver-named-literals")?;
    write(
        &root,
        &[
            (
                "kinds.ts",
                "export type DiskType = 'Disk'\nexport const Disk: DiskType = 'Disk'\n\
                 export const Lamp = 'Lamp'\nexport type LampType = typeof Lamp\n",
            ),
            (
                "nodes.ts",
                "import type * as Kind from './kinds'\n\
                 export class Disk { declare type: Kind.DiskType; halt() {} }\n\
                 export class Lamp { declare type: Kind.LampType; halt() {} }\n",
            ),
        ],
    )?;
    let head = "import * as Kind from './kinds'\nimport { Disk, Lamp } from './nodes'";
    let (disk, lamp) = ("halt nodes.ts:2", "halt nodes.ts:3");
    assert_bodies(
        &root,
        head,
        &[
            (
                "function taken(x: Disk | Lamp) { if (x.type === Kind.Disk) x.halt() }",
                &[disk],
                &[lamp],
            ),
            (
                "function taken(x: Disk | Lamp) { if (x.type === Kind.Disk) return; x.halt() }",
                &[lamp],
                &[disk],
            ),
            (
                "function taken(x: Disk | Lamp) { if (x.type === Kind.Other) x.halt() }",
                &[disk, lamp],
                &[],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A variable without a first value is what its branches assign.
#[test]
fn a_late_variable_has_the_types_it_is_assigned() -> TestResult {
    let root = support::exclusive_dir("receiver-late-values")?;
    write(
        &root,
        &[(
            "units.ts",
            "export class Disk { halt() {} next() { return new Disk() } }\nexport class Lamp { halt() {} }\n\
             export class Decoy { halt() {} }\nexport function pick(): Lamp { return new Lamp() }\n\
             export class Host { pick(): Lamp { return new Lamp() } }\n",
        )],
    )?;
    let head = "import { Disk, Lamp, Decoy, Host, pick } from './units'";
    let (disk, lamp, decoy) = ("halt units.ts:1", "halt units.ts:2", "halt units.ts:3");
    assert_bodies(
        &root,
        head,
        &[
            (
                "function taken(f: any) { let e; if (f) e = new Lamp(); else e = new Disk(); e.halt() }",
                &[disk, lamp],
                &[decoy],
            ),
            (
                "function taken(f: any) { let e = null; if (f) { e = pick() } e.halt() }",
                &[lamp],
                &[disk, decoy],
            ),
            (
                "function taken(f: Disk) { let e = f; while (e) { e = e.next() } e.halt() }",
                &[disk],
                &[lamp, decoy],
            ),
            // The value is read where it is assigned.
            (
                "function taken(f: any) { let e; if (f) { const h = new Host(); e = h.pick() } e.halt() }",
                &[lamp],
                &[disk, decoy],
            ),
            // One value nobody knows leaves nothing.
            (
                "function taken(f: any) { let e; if (f) e = new Lamp(); else e = f(); e.halt() }",
                &[],
                &[disk, lamp, decoy],
            ),
            (
                "function taken(f: any) { let e; for (e of f) { } if (f) e = new Lamp(); e.halt() }",
                &[],
                &[disk, decoy],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `T` of a generic callback is what the container in front of it holds.
#[test]
fn a_generic_callback_receives_what_the_container_holds() -> TestResult {
    let root = support::exclusive_dir("receiver-generic-callbacks")?;
    write(
        &root,
        &[(
            "units.ts",
            "export class Disk { halt() {} }\nexport class Decoy { halt() {} }\n\
             export interface Dict<T> { [name: string]: T }\nexport interface View<T> { readonly [name: string]: T }\n\
             export type Disks = Dict<Disk>\n\
             export interface Sized<T> { [name: string]: T; size: number }\n\
             export function mapValue<T, V>(of: View<T>, run: (value: T, key: string) => V): Dict<V> { return {} }\n\
             export function each<T>(of: readonly T[], run: (value: T) => void): void {}\n\
             export function tell<T>(of: Dict<T>, run: (value: Event) => void): void {}\n\
             export class Hall { getDisks(): Disks { return {} } }\n",
        )],
    )?;
    let head = "import { Disk, Dict, Disks, Hall, Sized, mapValue, each, tell } from './units'";
    let (disk, decoy) = ("halt units.ts:1", "halt units.ts:2");
    assert_bodies(
        &root,
        head,
        &[
            (
                "function taken(m: Disks) { mapValue(m, (d) => d.halt()) }",
                &[disk],
                &[decoy],
            ),
            (
                "function taken(h: Hall) { mapValue(h.getDisks(), (d) => d.halt()) }",
                &[disk],
                &[decoy],
            ),
            (
                "function taken(m: Record<string, Disk>) { mapValue(m, (d) => d.halt()) }",
                &[disk],
                &[decoy],
            ),
            (
                "function taken(m: Disk[]) { each(m, (d) => d.halt()) }",
                &[disk],
                &[decoy],
            ),
            (
                "function taken(m: Dict<Disk>, k: string) { m[k].halt() }",
                &[disk],
                &[decoy],
            ),
            // The key, a parameter with its own type and a mixed interface say nothing.
            (
                "function taken(m: Disks) { mapValue(m, (_, d) => d.halt()) }",
                &[],
                &[disk, decoy],
            ),
            (
                "function taken(m: Disks) { tell(m, (d) => d.halt()) }",
                &[],
                &[disk, decoy],
            ),
            (
                "function taken(m: Dict<string>) { mapValue(m, (d) => d.halt()) }",
                &[],
                &[disk, decoy],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `await load()` is the module that `const load = () => import(..)` names.
#[test]
fn a_function_that_only_imports_stands_for_the_module() -> TestResult {
    let root = support::exclusive_dir("receiver-loaders")?;
    write(
        &root,
        &[
            (
                "page.ts",
                "export function render() {}\nexport class Page { open() {} }\n",
            ),
            ("decoy.ts", "export class Decoy { render() {} open() {} }\n"),
        ],
    )?;
    let head =
        "const load = () => import('./page')\nfunction loadPage() { return import('./page') }";
    assert_bodies(
        &root,
        head,
        &[
            (
                "async function taken() { const { render } = await load(); render() }",
                &["render page.ts:1"],
                &["decoy.ts"],
            ),
            (
                "async function taken() { const { render: draw } = await loadPage(); draw() }",
                &["render page.ts:1"],
                &["decoy.ts"],
            ),
            (
                "async function taken() { const page = await load(); page.render() }",
                &["render page.ts:1"],
                &["decoy.ts"],
            ),
            (
                "async function taken(load: any) { const { render } = await load(); render() }",
                &[],
                &["page.ts", "decoy.ts"],
            ),
            (
                "async function taken(x: any) { const { render } = await x.load(); render() }",
                &[],
                &["page.ts", "decoy.ts"],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A class that a constant holds is a class: it has members, a base and instances.
#[test]
fn a_class_held_by_a_constant_is_a_class() -> TestResult {
    let root = support::exclusive_dir("receiver-class-values")?;
    write(
        &root,
        &[(
            "router.ts",
            "export class Router<T> { add() {} on() {} }\nexport class Decoy { add() {} on() {} }\n",
        )],
    )?;
    let head = "import { Router } from './router'";
    let (router, decoy) = ("router.ts:1", "router.ts:2");
    assert_bodies(
        &root,
        head,
        &[
            (
                "const Exporter = class<T> extends Router<T> { run() { this.add() } }\n\
                 function taken() { new Exporter<string>().on() }",
                &["on router.ts:1"],
                &[decoy],
            ),
            (
                "function taken() { const Local = class extends Router<string> {}; const r = new Local(); r.add() }",
                &["add router.ts:1"],
                &[decoy],
            ),
            (
                "const Exporter = make(class extends Router<string> {})\nfunction taken() { new Exporter().on() }",
                &[],
                &[router, decoy],
            ),
        ],
    )?;
    write(
        &root,
        &[(
            "use.ts",
            "import { Router } from './router'\nexport const Exporter = class extends Router<string> { taken() { this.add() } }\n",
        )],
    )?;
    assert_members(&root, "taken", &["add router.ts:1"], &[decoy, "?"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `const { open } = Deno` takes a member out of a namespace that every file sees.
#[test]
fn a_member_taken_out_of_a_global_namespace_is_followed() -> TestResult {
    let root = support::exclusive_dir("receiver-global-members")?;
    write(
        &root,
        &[
            (
                "deno.d.ts",
                "declare namespace Deno {\n  export function open(path: string): void\n}\n",
            ),
            ("decoy.ts", "export class Decoy { open() {} }\n"),
        ],
    )?;
    assert_bodies(
        &root,
        "",
        &[
            (
                "export function taken() { const { open } = Deno; open('x') }",
                &["open deno.d.ts:2"],
                &["decoy.ts"],
            ),
            (
                "export function taken() { return Deno.open }",
                &["open deno.d.ts:2"],
                &["decoy.ts"],
            ),
            (
                "export function taken(Deno: any) { const { open } = Deno; open('x') }",
                &[],
                &["deno.d.ts", "decoy.ts"],
            ),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A call through a function pointer reaches what initializers, assignments and callers store in
/// it, never a function of the same name that nobody stores.
#[test]
fn a_function_pointer_leads_to_the_functions_it_holds() -> TestResult {
    let root = support::exclusive_dir("receiver-function-pointers")?;
    write(
        &root,
        &[
            (
                "ops.h",
                "#ifndef OPS_H\n#define OPS_H\ntypedef int (*visit_fn)(int value);\n\
                 struct file_ops {\n  int version;\n  int (*open)(int fd);\n  int (*close)(int fd);\n};\n\
                 extern const struct file_ops disk_ops;\nint each(visit_fn fn);\nvoid on(visit_fn fn);\n#endif\n",
            ),
            (
                "disk.c",
                "#include \"ops.h\"\nstatic int disk_open(int fd) { return fd; }\nstatic int disk_close(int fd) { return fd; }\n\
                 const struct file_ops disk_ops = {\n  .version = 1,\n  .open = disk_open,\n  .close = disk_close,\n};\n",
            ),
            (
                "net.c",
                "#include \"ops.h\"\nstatic int net_open(int fd) { return fd; }\nstatic int net_close(int fd) { return fd; }\n\
                 const struct file_ops net_ops = { 2, net_open, net_close };\nstatic int open(int fd) { return fd; }\n",
            ),
            (
                "hook.c",
                "#include \"ops.h\"\nstatic visit_fn hook;\nstatic int seen(int v) { return v; }\nstatic int other(int v) { return v; }\n\
                 void on(visit_fn fn) { hook = fn; }\nvoid start(void) { on(seen); each(other); }\n\
                 int each(visit_fn fn) { return fn(3); }\nint fire(void) { return hook(4); }\n",
            ),
        ],
    )?;
    let (disk_open, net_open) = ("disk_open disk.c:2?", "net_open net.c:2?");
    let (add, sub) = ("add use.c:2", "sub use.c:3");
    let cases: &[(&str, &[&str], &[&str])] = &[
        (
            "int taken(const struct file_ops *ops) { return ops->open(1); }",
            &[disk_open, net_open],
            &["close", "net.c:5"],
        ),
        (
            "int taken(const struct file_ops *ops) { return (*ops->close)(1); }",
            &["disk_close", "net_close"],
            &["open"],
        ),
        (
            "int taken(void) { return disk_ops.open(1); }",
            &[disk_open],
            &["net_open"],
        ),
        (
            "static const struct { const char *name; int (*run)(int); } table[] = { { \"a\", add }, { \"b\", sub } };\nint taken(int i) { return table[i].run(1); }",
            &[add, sub],
            &["disk"],
        ),
        (
            "static int (*handlers[])(int) = { add, sub };\nint taken(int i) { return handlers[i](1); }",
            &[add, sub],
            &["disk"],
        ),
        (
            "int taken(int f) { int (*pick)(int) = f ? add : &sub; return pick(1); }",
            &[add, sub],
            &["disk"],
        ),
        (
            "int taken(int f) { visit_fn hook = add; return hook(f); }",
            &[add],
            &["seen", "sub"],
        ),
        (
            "int taken(struct file_ops *ops, int close) { ops->version = close; return ops->version; }",
            &[],
            &["disk_close"],
        ),
        (
            "#ifdef FAST\nint slow(void) {\n#else\nint slow(int n) {\n#endif\n  return 0; }\nstatic struct file_ops mine = { .open = add };\nint taken(void) { return mine.open(1); }",
            &[add],
            &["sub", "disk"],
        ),
        (
            "int taken(void) { struct file_ops mine = { .open = add, .close = sub }; return mine.open(1); }",
            &[add],
            &["sub.c", "disk", "net"],
        ),
        (
            "int taken(void (*done)(void)) { done(); return 0; }",
            &[],
            &["add", "sub", "seen"],
        ),
        (
            "int taken(int open) { return open + 1; }",
            &[],
            &["disk_open", "net.c"],
        ),
    ];
    for (body, expected, absent) in cases {
        let source = format!(
            "#include \"ops.h\"\nstatic int add(int n) {{ return n; }}\nstatic int sub(int n) {{ return n; }}\n{body}\n"
        );
        write(&root, &[("use.c", &source)])?;
        assert_members(&root, "taken", expected, absent)
            .map_err(|error| format!("{body}: {error}"))?;
    }
    // `on(seen)` stores its argument, `each(other)` calls its own.
    assert_members(&root, "fire", &["seen hook.c:3?"], &["other"])?;
    assert_members(&root, "hook.c::each", &["other :4?"], &["seen"])?;
    // Stored functions are used, so nothing calls them dead.
    let output = support::command(BINARY, &root)
        .args(["show", "disk_open", "-C"])
        .arg(&root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    assert!(card.contains("< disk_ops disk.c:6 uses"), "{card}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C++: a call through a base runs what overrides the method, no other overload of the class; a
/// class that a function declares has its name there alone.
#[test]
fn cpp_calls_through_a_base_run_what_overrides_it() -> TestResult {
    let root = support::exclusive_dir("receiver-cpp-overrides")?;
    write(
        &root,
        &[
            (
                "order.h",
                "class Slice {};\nclass Key {};\nclass Order {\n public:\n  virtual int Compare(const Slice& a, const Slice& b) const = 0;\n};\nclass KeyOrder : public Order {\n public:\n  int Compare(const ns::Slice& x, const Slice& y = Slice()) const override;\n  int Compare(const Key& a, const Key& b) const;\n};\n",
            ),
            (
                "one.cc",
                "#include \"order.h\"\nint sorts(Order* order, Slice a) { return order->Compare(a, a); }\nvoid first() {\n  struct Report { void Lost(int a) {} };\n  Report report;\n  report.Lost(1);\n}\n",
            ),
            (
                "two.cc",
                "void second() {\n  struct Report { void Lost(int a) {} };\n  Report report;\n  report.Lost(1);\n}\nvoid outside() {\n  Report report;\n  report.Lost(1);\n}\n",
            ),
        ],
    )?;
    assert_members(
        &root,
        "sorts",
        &["Compare order.h:5", "Compare order.h:9?"],
        &[":10"],
    )?;
    assert_members(&root, "first", &["Lost one.cc:4"], &["two.cc"])?;
    assert_members(&root, "second", &["Lost two.cc:2"], &["one.cc"])?;
    assert_members(&root, "outside", &[], &["Lost"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A C++ call reaches the member of what a smart pointer, container, cast or `auto` holds, and
/// never the same name of another class.
#[test]
fn cpp_receivers_are_followed_through_what_holds_them() -> TestResult {
    let root = support::exclusive_dir("receiver-cpp-values")?;
    write(
        &root,
        &[(
            "store.h",
            "#pragma once\n#include <map>\n#include <memory>\n#include <vector>\nnamespace app {\n\
             class Store {\n public:\n  explicit Store(int id);\n  void open();\n  Store& self();\n  static Store* make();\n};\n\
             class Decoy {\n public:\n  Decoy();\n  void open();\n  void get();\n  void reset();\n  void size();\n};\n\
             struct Key { int operator()(int id) const; };\n\
             template <class T> class Box {\n public:\n  T* get();\n};\n\
             struct Hall {\n  std::unique_ptr<Store> store_;\n  std::vector<Store> all_;\n  std::map<int, Store*> by_id_;\n  std::shared_ptr<Store> shared();\n};\n\
             using StorePtr = std::unique_ptr<Store>;\n}\n",
        )],
    )?;
    let open = "open store.h:9";
    for body in [
        "void taken(std::unique_ptr<Store> p) { p->open(); }",
        "void taken(const std::shared_ptr<Store>& p) { (*p).open(); }",
        "void taken(StorePtr p) { p.get()->open(); }",
        "void taken() { auto p = std::make_unique<Store>(1); p->open(); }",
        "void taken() { auto s = Store::make(); s->self().open(); }",
        "void taken(std::vector<Store>& v) { for (auto& s : v) s.open(); }",
        "void taken(std::vector<Store>& v) { v[0].open(); }",
        "void taken(std::vector<std::unique_ptr<Store>>& v) { v.back()->open(); }",
        "void taken(std::map<int, Store>& m) { for (auto& [id, s] : m) { s.open(); } }",
        "void taken(std::map<int, Store>& m) { auto it = m.find(1); it->second.open(); }",
        "void taken(Hall& h) { h.store_->open(); }",
        "void taken(Hall& h) { h.by_id_[1]->open(); }",
        "void taken(Hall& h) { h.shared()->open(); }",
        "void taken(void* raw) { static_cast<Store*>(raw)->open(); }",
        "void taken(Box<Store>& box) { box.get()->open(); }",
        "void taken(Decoy& s) { { std::unique_ptr<Store> s(Store::make()); s->open(); } }",
    ] {
        write(&root, &[("use.cc", &cpp_use(body))])?;
        assert_members(&root, "taken", &[open], &["store.h:17", "?"])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    for (body, expected) in [
        ("void taken(Key key) { key(3); }", "operator() store.h:21"),
        ("void taken() { app::Store::make(); }", "make store.h:11"),
        (
            "struct Room { Room() : store_(1), size_(2), spare_(nullptr) {} Store store_; int size_; Decoy* spare_; };\nvoid taken() { Room room; }",
            "Room use.cc",
        ),
    ] {
        write(&root, &[("use.cc", &cpp_use(body))])?;
        assert_members(&root, "taken", &[expected], &["Decoy"])
            .map_err(|error| format!("{body}: {error}"))?;
    }
    // `store_(1)` constructs a member, `spare_(nullptr)` fills a pointer.
    assert_members(&root, "use.cc::Room.Room", &["Store store.h:6"], &["Decoy"])?;
    for body in [
        // Members of the pointer and of the container themselves.
        "void taken(std::unique_ptr<Store> p) { p.reset(); p.get(); }",
        "void taken(std::vector<Store>& v) { v.size(); }",
        "void taken(std::unique_ptr<Foreign> p) { p->open(); }",
        "void taken(std::vector<int>& v) { for (auto& s : v) s.open(); }",
        "template <class T> void taken(T& t) { t.open(); }",
    ] {
        write(&root, &[("use.cc", &cpp_use(body))])?;
        let exact = targets(&root, "taken")?;
        let wrong = exact
            .iter()
            .any(|it| it.contains("store.h") && !it.ends_with('?') && !it.contains("Store "));
        assert!(!wrong, "{body}: {exact:?}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

fn cpp_use(body: &str) -> String {
    format!("#include \"store.h\"\nnamespace app {{\n{body}\n}}\n")
}

/// C functions whose head a macro writes are symbols with their callers and callees.
#[test]
fn c_functions_named_by_macros_have_callers_and_callees() -> TestResult {
    let root = support::exclusive_dir("receiver-c-macro-heads")?;
    write(
        &root,
        &[(
            "store.c",
            "#define PRIV(name) store_##name\n#define INLINE static inline\n#define METHOD(type, name) void type##_##name(void)\n\
             int PRIV(add)(int a) {\n  return a;\n}\n\
             METHOD(Store, open) {\n  PRIV(add)(1);\n}\n\
             INLINE int\ncount(void) {\n#ifdef FAST\n  total |= PRIV(add)(2);\n#endif\n  return 0;\n}\n\
             void setup(void) {\n  count();\n}\n",
        )],
    )?;
    assert_members(&root, "store.c::open", &["add store.c:4"], &["?"])?;
    assert_members(&root, "store.c::count", &["add :4", "INLINE :2"], &["?"])?;
    assert_members(&root, "store.c::setup", &["count store.c:10"], &["?"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Objective-C messages reach the method of the receiver's class with the whole selector.
#[test]
fn objective_c_messages_follow_receiver_and_selector() -> TestResult {
    let root = support::exclusive_dir("receiver-objc")?;
    write(
        &root,
        &[
            (
                "Store.h",
                "#import <Foundation/Foundation.h>\n@protocol Saving\n- (void)save;\n@end\n@interface Store : NSObject <Saving>\n+ (instancetype)open:(NSString *)path;\n- (void)open:(NSString *)path;\n- (void)open:(NSString *)path mode:(int)mode API_AVAILABLE(ios(10), macosx(10.12));\n@end\n@interface Vault : Store\n@end\n@interface Decoy : NSObject\n- (void)open:(NSString *)path;\n- (void)save;\n@end\n",
            ),
            (
                "Store.m",
                "#import \"Store.h\"\n@implementation Store\n+ (instancetype)open:(NSString *)path { return nil; }\n- (void)open:(NSString *)path {}\n- (void)open:(NSString *)path mode:(int)mode {}\n- (void)save {\n#if TARGET_OS_IOS\n  if (self) {\n  } else\n#endif\n  { log(1); }\n}\n@end\n@implementation Vault\n@end\n",
            ),
            (
                "Decoy.m",
                "#import \"Store.h\"\n@implementation Decoy\n- (void)open:(NSString *)path {}\n- (void)save {}\n@end\n",
            ),
        ],
    )?;
    for (body, expected) in [
        (
            "- (void)run:(Store *)s { [s open:@\"a\"]; }",
            "open Store.m:4",
        ),
        (
            "- (void)run:(Store *)s { [s open:@\"a\" mode:1]; }",
            "open Store.m:5",
        ),
        ("- (void)run { [Store open:@\"a\"]; }", "open Store.m:3"),
        (
            "- (void)run:(Vault *)v { [v open:@\"a\"]; }",
            "open Store.m:4",
        ),
        (
            "- (void)run:(NSArray *)all { for (Store *s in all) { [s save]; } }",
            "save Store.m:6",
        ),
        (
            "- (void)run { __block Store *s = nil; [s save]; }",
            "save Store.m:6",
        ),
        (
            "- (void)run:(NSArray *)all { [all each:^(Store *s, BOOL *stop) { [s save]; }]; }",
            "save Store.m:6",
        ),
        (
            "- (void)run:(NSArray *)a API_AVAILABLE(ios(10)) { Store *s = [[Store alloc] init]; [s save]; }",
            "save Store.m:6",
        ),
    ] {
        let source = format!("#import \"Store.h\"\n@implementation Runner\n{body}\n@end\n");
        write(&root, &[("Runner.m", &source)])?;
        let others = [
            "Store.m:3",
            "Store.m:4",
            "Store.m:5",
            "Store.m:6",
            "Decoy",
            "?",
        ];
        let absent: Vec<&str> = others
            .into_iter()
            .filter(|place| !expected.ends_with(place))
            .collect();
        assert_members(&root, "Runner.m::run", &[expected], &absent)
            .map_err(|error| format!("{body}: {error}"))?;
    }
    // What an `id` holds is unknown.
    let body =
        "#import \"Store.h\"\n@implementation Runner\n- (void)run:(id)any { [any save]; }\n@end\n";
    write(&root, &[("Runner.m", body)])?;
    let found = targets(&root, "Runner.m::run")?;
    assert!(
        found
            .iter()
            .all(|it| !it.starts_with("save") || it.ends_with('?')),
        "{found:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Java tells overloads apart by the types of the arguments.
#[test]
fn java_overloads_are_chosen_by_their_arguments() -> TestResult {
    let root = support::exclusive_dir("receiver-java-overloads")?;
    write(
        &root,
        &[(
            "Out.java",
            "package a;\nimport java.io.*;\nclass Node {\n  Node top() { return this; }\n}\nclass Leaf extends Node {\n  Leaf top(String name) { return this; }\n}\n@interface Since { double value(); }\nenum Color { RED }\nclass Out {\n  Out put(String text) { return this; }\n  Out put(Node node) { return this; }\n  @SuppressWarnings({\"unchecked\", \"a rather long reason that would take the room of the parameter types away\"})\n  Out put(Color color) throws IOException, IllegalStateException { return this; }\n  Out put(long number) { return this; }\n  Out put(double number) { return this; }\n  Out put(Object any) { return this; }\n  Out put(Reader in) { return this; }\n  Out put(Runnable work, String... names) { return this; }\n}\n",
        )],
    )?;
    let single = [
        ("Out o", "o.put(\"a\" + 1);", "put Out.java:12"),
        ("Out o, Leaf leaf", "o.put(leaf);", "put Out.java:13"),
        ("Out o, Object x", "o.put((Leaf) x);", "put Out.java:13"),
        ("Out o", "o.put(new Leaf().top());", "put Out.java:13"),
        ("Out o", "o.put(Color.RED);", "put Out.java:14"),
        ("Out o", "o.put(1);", "put Out.java:16"),
        ("Out o, float f", "o.put(f);", "put Out.java:17"),
        ("Out o, int[] all", "o.put(all);", "put Out.java:18"),
        (
            "Out o, Since since",
            "o.put(since.value());",
            "put Out.java:17",
        ),
        ("Out o", "o.put(() -> {}, \"a\", \"b\");", "put Out.java:20"),
        ("Object o", "((Out) o).put(\"a\");", "put Out.java:12"),
        ("Leaf leaf", "leaf.top();", "top Out.java:4"),
        ("Leaf leaf", "leaf.top(\"a\");", "top Out.java:7"),
    ];
    for (parameters, body, expected) in single {
        let source =
            format!("package a;\nclass Use {{\n  void run({parameters}) {{ {body} }}\n}}\n");
        write(&root, &[("Use.java", &source)])?;
        let name = expected.split(' ').next().unwrap_or_default();
        let found: Vec<String> = targets(&root, "Use.run")?
            .into_iter()
            .filter(|target| target.starts_with(&format!("{name} ")))
            .collect();
        if body.contains("top())") {
            assert!(found.contains(&expected.to_owned()), "{body}: {found:?}");
        } else {
            assert_eq!(found, [expected], "{body}");
        }
    }
    // What the text does not tell leaves every overload that takes one argument.
    let source = "package a;\nclass Use {\n  void run(Out o) { o.put(Files.open()); }\n}\n";
    write(&root, &[("Use.java", source)])?;
    let found = targets(&root, "Use.run")?;
    let open = found
        .iter()
        .filter(|target| target.starts_with("put "))
        .count();
    assert!(open >= 7, "{found:?}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A nested class is visible in its enclosing class wherever the file stands in the index.
#[test]
fn nested_class_receivers_do_not_depend_on_the_file_order() -> TestResult {
    let root = support::exclusive_dir("receiver-nested-order")?;
    let java = "package a;\nclass Use {\n  void setUp() {}\n  void run() { Row row = new Row(1); row.text(); }\n  void other() {}\n  static class Row {\n    Row(int a) {}\n    String text() { return null; }\n  }\n}\n";
    let other =
        "package a;\nclass Elsewhere {\n  static class Row { String text() { return null; } }\n}\n";
    write(&root, &[("Use.java", java), ("Zed.java", other)])?;
    for before in [
        "class A {}",
        "class A { void a() {} }",
        "class A { void a() {} void b() {} }",
    ] {
        write(&root, &[("A.java", &format!("package a;\n{before}\n"))])?;
        let found = targets(&root, "Use.run")?;
        assert!(
            found.contains(&"text Use.java:8".to_owned()),
            "{before}: {found:?}"
        );
        assert!(
            !found.iter().any(|target| target.contains("Zed.java")),
            "{before}: {found:?}"
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Bodies of enum constants and anonymous classes, constants as receivers and nested classes of a
/// class above name their methods in Java.
#[test]
fn java_bodies_constants_and_inherited_classes_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-java-bodies")?;
    write(
        &root,
        &[
            (
                "Field.java",
                "package a;\ninterface Shape {\n  int range();\n  class Stopped {}\n}\nenum Field implements Shape {\n  DAY {\n    public int range() { return 1; }\n    int day() { return range(); }\n  },\n  WEEK {\n    public int range() { return 2; }\n    int week() { return this.range() + shared(); }\n  };\n  int check(int a) { return a; }\n  static int shared() { return 1; }\n}\nclass Other { int check(int a) { return a; } }\n",
            ),
            (
                "b/Use.java",
                "package a.b;\nimport static a.Field.DAY;\nimport a.Field;\nimport a.Shape;\nclass Use implements Shape {\n  int bare() { return DAY.check(1); }\n  int path() { return Field.WEEK.check(1); }\n  int local(Other DAY) { return DAY.check(1); }\n  Object body() {\n    return new Object() {\n      int inner() { return helper(); }\n      private int helper() { return 1; }\n    };\n  }\n  void stop() { throw new Stopped(); }\n  public int range() { return 0; }\n}\nclass Helper { int helper() { return 2; } }\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("DAY.day", &["range Field.java:8"][..]),
        (
            "WEEK.week",
            &["range Field.java:12", "shared Field.java:16"],
        ),
        ("Use.bare", &["check Field.java:15", "DAY Field.java:7"]),
        ("Use.path", &["check Field.java:15", "WEEK Field.java:11"]),
        ("inner", &["helper b/Use.java:12"]),
        ("Use.stop", &["Stopped Field.java:4"]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| !target.starts_with("Field "));
        found.sort();
        let mut expected: Vec<String> = expected.iter().map(ToString::to_string).collect();
        expected.sort();
        assert_eq!(found, expected, "{caller}");
    }
    let local = targets(&root, "Use.local")?;
    assert!(
        !local.iter().any(|target| target.contains("Field.java:15")),
        "{local:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// C# names whose type stands in no declaration, and overloads by the types of the arguments.
#[test]
fn csharp_values_and_overloads_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-csharp-values")?;
    write(
        &root,
        &[(
            "Shop.cs",
            "namespace Shop.Data;\npublic interface IStore { Row Load(int id); }\npublic class Row {\n  public void Sell(string name) {}\n  public void Sell(int count) {}\n  public void Sell(Row other) {}\n}\npublic class Cell { public void Sell(string name) {} public Row Load(int id) { return null; } }\npublic class Options { public void Use(string name) {} }\npublic class Table { public Row Row() { return null; } }\npublic static class Setup {\n  public static Row AddShop(this Table table, Action<Options> configure) { return null; }\n}\n",
        )],
    )?;
    for (parameters, body, expected) in [
        ("object o", "((Row)o).Sell(1);", "Sell Shop.cs:5"),
        ("object o", "(o as Row)?.Sell(\"a\");", "Sell Shop.cs:4"),
        ("object o", "var r = (Row)o; r.Sell(r);", "Sell Shop.cs:6"),
        (
            "Provider p",
            "var s = p.GetRequiredService<IStore>(); s.Load(1);",
            "Load Shop.cs:2",
        ),
        (
            "Provider p",
            "p.GetService<IStore>().Load(1).Sell($\"a\");",
            "Sell Shop.cs:4",
        ),
        (
            "IEnumerable<Row> rows",
            "foreach (var r in rows) { r.Sell(nameof(r)); }",
            "Sell Shop.cs:4",
        ),
        (
            "List<Row> rows",
            "var r = rows.First(x => x.Ok); r.Sell(2);",
            "Sell Shop.cs:5",
        ),
        ("Table t", "t.AddShop(o => o.Use(\"a\"));", "Use Shop.cs:9"),
        ("Table t", "t.AddShop(o => { }).Sell(3);", "Sell Shop.cs:5"),
        (
            "Table t",
            "var r = new Data.Row(); r?.Sell(1);",
            "Sell Shop.cs:5",
        ),
        ("Table t", "void Inner() {} Inner();", "Inner Web/Use.cs:3"),
    ] {
        let source = format!(
            "namespace Shop.Web;\nusing Data;\nclass Use {{ void Run({parameters}) {{ {body} }} }}\n"
        );
        write(&root, &[("Web/Use.cs", &source)])?;
        let name = expected.split(' ').next().unwrap_or_default();
        let mut found = targets(&root, "Use.Run")?;
        found.retain(|target| target.starts_with(&format!("{name} ")));
        for target in &mut found {
            *target = target.trim_end_matches('?').to_owned();
        }
        assert_eq!(found, [expected], "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// A .NET project sees only the projects it references: test projects repeat their helpers.
#[test]
fn dotnet_projects_see_what_they_reference() -> TestResult {
    let root = support::exclusive_dir("receiver-dotnet-projects")?;
    let helper = "namespace Shop.Tests.Support;\nstatic class Some { public static int Row() { return 1; } }\n";
    let project = |references: &str| {
        format!(
            "<Project Sdk=\"Microsoft.NET.Sdk\"><ItemGroup>{references}</ItemGroup></Project>\n"
        )
    };
    let uses =
        "namespace Shop.Tests;\nclass RowTests { void Run() { Some.Row(); Store.Open(); } }\n";
    let store = "namespace Shop;\nclass Store { public static void Open() {} }\n";
    write(
        &root,
        &[
            (
                "a/A.Tests.csproj",
                &project("<Using Include=\"Shop.Tests.Support\" />"),
            ),
            ("a/Some.cs", helper),
            ("a/RowTests.cs", uses),
            ("b/B.Tests.csproj", &project("")),
            ("b/Some.cs", helper),
            ("src/Shop.csproj", &project("")),
            ("src/Store.cs", store),
        ],
    )?;
    assert_eq!(
        targets(&root, "RowTests.Run")?,
        ["Row a/Some.cs:2", "Open src/Store.cs:2?"],
        "nothing references the project of the store"
    );
    let reference = "<ProjectReference Include=\"..\\src\\Shop.csproj\" /><Using Include=\"Shop.Tests.Support\" />";
    write(&root, &[("a/A.Tests.csproj", &project(reference))])?;
    assert_eq!(
        targets(&root, "RowTests.Run")?,
        ["Row a/Some.cs:2", "Open src/Store.cs:2"]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// VB.NET: modules, awaited calls, nested classes, `With` and names without regard to case.
#[test]
fn vbnet_calls_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-vbnet")?;
    write(
        &root,
        &[(
            "Shop.vb",
            "Public Module Helper\n    Public Function Clean(text As String) As String\n        Return text\n    End Function\n    Public Class Row\n        Public Async Function Load(id As Integer) As Task(Of Row)\n            Await Refresh(id)\n        End Function\n        Public Sub Refresh(id As Integer)\n        End Sub\n    End Class\n    Public Current As Row\nEnd Module\nPublic Class Cell\n    Public Sub Refresh(id As Integer)\n    End Sub\nEnd Class\n",
        )],
    )?;
    for (body, expected) in [
        ("Await Current.Load(1)", "Load Shop.vb:6"),
        ("Dim s = $\"{Clean(\"a\")}\"", "Clean Shop.vb:2"),
        ("Dim r As New Row()\n  r.refresh(1)", "Refresh Shop.vb:9"),
        (
            "With New Row()\n  .Refresh(1)\n  End With",
            "Refresh Shop.vb:9",
        ),
        ("CType(o, Cell).Refresh(1)", "Refresh Shop.vb:15"),
        ("App.GetService(Of Cell).Refresh(1)", "Refresh Shop.vb:15"),
        (
            "Dim r = Await Current.Load(1)\n  r.Refresh(1)",
            "Refresh Shop.vb:9",
        ),
        (
            "For Each c In cells\n  c.Refresh(1)\n  Next",
            "Refresh Shop.vb:15",
        ),
    ] {
        let source = format!(
            "Class Use\n Async Sub Run(o As Object, cells As List(Of Cell))\n  {body}\n End Sub\nEnd Class\n"
        );
        write(&root, &[("Use.vb", &source)])?;
        let name = expected.split(' ').next().unwrap_or_default();
        let mut found = targets(&root, "Use.Run")?;
        found.retain(|target| target.starts_with(&format!("{name} ")));
        for target in &mut found {
            *target = target.trim_end_matches('?').to_owned();
        }
        assert_eq!(found, [expected], "{body}");
    }
    assert_eq!(targets(&root, "Row.Load")?, ["Refresh Shop.vb:9"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: cases with values, members without their type, properties, closure parameters and the
/// targets that `Package.swift` places.
#[test]
fn swift_values_reach_their_members() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-values")?;
    write(
        &root,
        &[
            (
                "Package.swift",
                "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(name: \"Shop\", targets: [.target(name: \"Shop\", path: \"Sources\")])\n",
            ),
            (
                "Sources/Model/Name.swift",
                "enum Name {\n  case long(String), short(Character)\n  case none\n  init(_ text: String) { self = .long(text) }\n}\nenum Size { case none, short }\nstruct Row {\n  var store: Store\n  func sell() {}\n}\nstruct Store {\n  func load() -> Row? { nil }\n  func each(_ body: (Row, Int) -> Void) {}\n  func show(_ name: Name, at size: Size) {}\n  let mark = \"/*\"\n}\n",
            ),
        ],
    )?;
    assert_eq!(
        targets(&root, "Name.init")?,
        ["long Sources/Model/Name.swift:2"]
    );
    for (body, expected) in [
        (
            "row.store.show(.short(\"a\"), at: .none)",
            &["show 14", "short 2", "none 6"][..],
        ),
        (
            "let next = row.store.load()\n    next?.sell()",
            &["load 12", "sell 9"],
        ),
        ("for one in rows { one.sell() }", &["sell 9"]),
        ("rows.forEach { $0.sell() }", &["sell 9"]),
        (
            "row.store.each { one, _ in one.sell() }",
            &["each 13", "sell 9"],
        ),
        ("let name = Name.short(\"a\")", &["short 2"]),
    ] {
        let source =
            format!("struct Use {{\n  func run(row: Row, rows: [Row]) {{\n    {body}\n  }}\n}}\n");
        write(&root, &[("Sources/Rules/Use.swift", &source)])?;
        let mut found: Vec<String> = targets(&root, "Use.run")?
            .into_iter()
            .map(|target| {
                target
                    .replace("Sources/Model/Name.swift:", "")
                    .trim_end_matches('?')
                    .to_owned()
            })
            .filter(|target| !target.starts_with(|ch: char| ch.is_ascii_uppercase()))
            .collect();
        found.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: overloads that only the forms of the arguments and the closure behind the brackets
/// tell apart.
#[test]
fn swift_arguments_choose_their_overload() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-overloads")?;
    write(
        &root,
        &[(
            "Sources/Shop/Rows.swift",
            "enum Kind { case space, word }\nenum Mark {\n  case space(String)\n  case end\n}\nclass Rows {\n  func find(of mark: Mark, in range: Range<Int>) -> Int? { nil }\n  func find(of mark: Mark, in range: ClosedRange<Int>) -> Int? { nil }\n  func find(of kind: Kind, in range: Range<Int>, if matches: (Int) -> Bool = { _ in true }) -> Int? { nil }\n  func add(_ mark: Mark) {}\n  func add(_ marks: [Mark]) {}\n  func add(_ text: String) {}\n  func each(only: Bool, _ body: (Int) -> Void) {}\n  func each(where matches: (Int) -> Bool, _ body: (Int) -> Void) {}\n}\n",
        )],
    )?;
    for (body, expected) in [
        ("rows.find(of: .space(\"a\"), in: 1 ..< 3)", &["find 7"][..]),
        ("rows.find(of: .space(\"a\"), in: 1 ... 3)", &["find 8"]),
        ("rows.find(of: .space, in: 1 ..< 3)", &["find 9"]),
        (
            "rows.find(of: .space, in: 1 ..< 3) { _ in true }",
            &["find 9"],
        ),
        ("rows.add(mark)", &["add 10"]),
        ("rows.add([.end])", &["add 11"]),
        ("rows.add(\"a \\(mark) b\")", &["add 12"]),
        ("rows.each(only: true) { _ in }", &["each 13"]),
        ("rows.each(where: { _ in true }) { _ in }", &["each 14"]),
        // Nothing tells the type of `other`: every overload stays, none is certain.
        ("rows.add(other)", &["add 10", "add 11", "add 12"]),
        // No overload takes these labels.
        ("rows.each(missing: true) { _ in }", &[]),
        ("rows.find(from: .end, in: 1 ..< 3)", &[]),
    ] {
        let source = format!("func run(rows: Rows, mark: Mark) {{\n  _ = {body}\n}}\n");
        write(&root, &[("Sources/Shop/Use.swift", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .iter()
            .map(|target| target.replace("Sources/Shop/Rows.swift:", ""))
            .filter(|target| {
                ["find", "add", "each"]
                    .iter()
                    .any(|name| target.starts_with(name))
            })
            .collect();
        assert!(
            found.iter().all(|target| target.ends_with('?')) || found.len() == 1,
            "{body}: {found:?}"
        );
        for target in &mut found {
            *target = target.trim_end_matches('?').to_owned();
        }
        found.sort();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: elements of lists, methods that extensions add to standard types, constants of a type,
/// the closure of an initializer and the owner of `extension Row.Cell`.
#[test]
fn swift_written_types_lead_to_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-written")?;
    write(
        &root,
        &[(
            "Sources/Shop/Rows.swift",
            "class Row {\n  struct Cell {}\n  func show() {}\n  func named() {}\n}\nclass Store {\n  var rows: [Row] = []\n  func end(at: Int) -> Int? { nil }\n}\nstruct Rule {\n  static let first = Rule(run: { _ in })\n  init(run: @escaping (Store) -> Void) {}\n  func apply() {}\n}\nextension Int { func moved() {} }\nextension ClosedRange { func moved() {} }\nextension String { func words() {} }\nextension Collection { func ending() {} }\nextension Row.Cell { func named() {} }\nclass Decoy {\n  func show() {}\n  func apply() {}\n  func words() {}\n  func ending() {}\n  func end(at: Int) -> Int? { nil }\n}\n",
        )],
    )?;
    for (body, expected) in [
        ("store.rows[0].show()", &["show 3"][..]),
        ("let one = store.rows[0]\n  one.show()", &["show 3"]),
        (
            "guard let end = store.end(at: 1) else { return }\n  end.moved()",
            &["end 8", "moved 15"],
        ),
        ("let all = 1 ... 3\n  all.moved()", &["moved 16"]),
        ("name.words()", &["words 17"]),
        ("store.rows.ending()", &["ending 18"]),
        ("Rule.first.apply()", &["apply 13", "first 11"]),
        ("_ = Rule { made in made.end(at: 1) }", &["end 8"]),
        ("cell.named()", &["named 19"]),
        ("spare?.show()", &["show 3"]),
        // `Int` has no such method, whoever else has one.
        ("count.words()", &[]),
    ] {
        let source = format!(
            "func run(store: Store, name: String, cell: Row.Cell, count: Int, spare: Row?) {{\n  {body}\n}}\n"
        );
        write(&root, &[("Sources/Shop/Use.swift", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .iter()
            .map(|target| target.replace("Sources/Shop/Rows.swift:", ""))
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.starts_with(|ch: char| ch.is_ascii_uppercase()))
            .collect();
        found.sort();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: members without their type in comparisons, lists and arguments of lists.
#[test]
fn swift_places_type_their_members() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-places")?;
    write(
        &root,
        &[(
            "Sources/Shop/Mark.swift",
            "enum Mark {\n  case word(String)\n  case end\n}\nenum Zone { case word(String) }\nclass Rows {\n  var marks: [Mark] = []\n  func last(before index: Int) -> Mark? { nil }\n  func find(if matches: (Mark) -> Bool) {}\n  func take(_ marks: [Mark]) {}\n}\nstruct Names: ExpressibleByArrayLiteral {\n  struct Part { static func long(_ a: String) -> Part { Part() } }\n  init(arrayLiteral parts: Part...) {}\n}\nstruct Decoy { static func long(_ a: String) -> Decoy { Decoy() } }\nfunc open(names: Names) {}\n",
        )],
    )?;
    for (body, expected) in [
        ("_ = rows.marks[0] == .word(\"a\")", &["word 2"][..]),
        (
            "_ = rows.last(before: 1) == .word(\"a\")",
            &["last 8", "word 2"],
        ),
        (
            "rows.find(if: { $0 == .word(\"a\") })",
            &["find 9", "word 2"],
        ),
        (
            "_ = [.word(\"a\"), .end].contains(mark)",
            &["end 3", "word 2"],
        ),
        ("rows.marks.append(.word(\"a\"))", &["word 2"]),
        ("rows.take([.word(\"a\")])", &["take 10", "word 2"]),
        ("let list: [Mark] = [.word(\"a\")]", &["word 2"]),
        ("let next = spare ?? .word(\"a\")", &["word 2"]),
        ("open(names: [.long(\"a\")])", &["long 13", "open 17"]),
        // Nothing tells which enum is meant.
        ("_ = other == .word(\"a\")", &[]),
    ] {
        let source = format!("func run(rows: Rows, mark: Mark, spare: Mark?) {{\n  {body}\n}}\n");
        write(&root, &[("Sources/Shop/Use.swift", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .iter()
            .map(|target| target.replace("Sources/Shop/Mark.swift:", ""))
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.starts_with(|ch: char| ch.is_ascii_uppercase()))
            .collect();
        found.sort();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: initializers of the compiler beside those of an extension, types of one name in several
/// types, private types of other files, associated types and texts outside of functions.
#[test]
fn swift_types_of_one_name_stay_apart() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-names")?;
    write(
        &root,
        &[
            (
                "Sources/Shop/Spec.swift",
                "struct Spec {\n  struct Element {\n    enum Form {\n      case long(String)\n    }\n    var base: Form\n    static func made(_ a: String) -> Element { self.init(base: .long(a)) }\n  }\n}\nextension Spec.Element {\n  init(text: String) { self = .made(text) }\n}\nstruct Decoy { static func long(_ a: String) -> Decoy { Decoy() } }\n",
            ),
            (
                "Sources/Shop/Split.swift",
                "struct Split {\n  struct Element {\n    enum Value {\n      case option(String)\n    }\n    var value: Value\n    static func option(_ a: String) -> Element { Element(value: .option(a)) }\n  }\n}\n",
            ),
            (
                "Sources/Shop/Name.swift",
                "enum Name {\n  case single(String)\n}\nstruct Help {\n  init(rows: Int, text: String) {}\n}\nstruct Hint {\n  init(_ text: String) {}\n}\nstruct Rule {\n  init(help: Help) {}\n}\nextension Rule {\n  init(help: Hint, more: Int) {}\n}\n",
            ),
            (
                "Sources/Shop/Mark.swift",
                "extension Character {\n  static let start: Character = \"<\"\n}\nextension Substring {\n  func collecting(until end: (Element) -> Bool) {}\n}\nextension StringProtocol {\n  func wrapped(to columns: Int) {}\n}\nstruct Paper { func wrapped(to columns: Int) {} }\n",
            ),
            (
                "Tests/ShopTests/Other.swift",
                "@testable import Shop\nprivate enum Name { case other }\n",
            ),
            (
                "Tests/ShopTests/Use.swift",
                "@testable import Shop\nlet first = 1\nlet sample = \"\"\"\n  a long\n  text\n  \"\"\"\nfunc expect(names: [Name]) {}\nfunc one() { expect(names: [.single(\"a\")]) }\nfunc text() { sample.wrapped(to: 40) }\n",
            ),
            (
                "Sources/Shop/Use.swift",
                "func until(text: String) {\n  let line = text[...]\n  line.collecting(until: { $0 == .start })\n}\nfunc help() { _ = Rule(help: .init(rows: 1, text: \"a\")) }\n",
            ),
            (
                "Package.swift",
                "// swift-tools-version:5.9\nimport PackageDescription\nlet package = Package(name: \"Shop\", targets: [.target(name: \"Shop\"), .testTarget(name: \"ShopTests\", dependencies: [\"Shop\"])])\n",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        (
            "Element.made",
            &["Element :2", "long :4"][..],
            &["init ", "Spec.swift:13"][..],
        ),
        (
            "Element.option",
            &[
                "Element Sources/Shop/Split.swift:2",
                "option Sources/Shop/Split.swift:4",
            ],
            &["Spec.swift"],
        ),
        (
            "one",
            &["single Sources/Shop/Name.swift:2"],
            &["Other.swift"],
        ),
        (
            "text",
            &["wrapped Sources/Shop/Mark.swift:8"],
            &["Mark.swift:10"],
        ),
        (
            "until",
            &[
                "collecting Sources/Shop/Mark.swift:5",
                "start Sources/Shop/Mark.swift:2",
            ],
            &["Spec.swift", "Split.swift"],
        ),
        (
            "help",
            &["init Sources/Shop/Name.swift:5"],
            &["Name.swift:8"],
        ),
    ] {
        assert_members(&root, caller, expected, absent)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: closures behind optional ones, comments and tight defaults in parameter lists, paths of
/// extensions, types written in them, and parameters that hide a function.
#[test]
fn swift_declarations_are_read_as_written() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-declarations")?;
    write(
        &root,
        &[
            (
                "Sources/Shop/Decl.swift",
                "struct Row { let id: Int }\nfunc sheet(shown: Bool, onDismiss: (() -> Void)? = nil, content: () -> Row) {}\nfunc listing(\n  _ row: Int, // the row, the first\n  at: Int /* a, b */\n) {}\nfunc tight(row: Int=1, at: Int) {}\nfunc body(_ x: Int) {}\nstruct Hold { let body: (Int) -> Void ; func call() { body(1) } }\nstruct Line { struct Cell {} }\nstruct Table { struct Cell {} }\nstruct Name { func label() {} }\nextension Line.Cell { func show() {} }\nextension Table.Cell { func show() {} }\nextension Notification.Name { func label() {} }\nextension Line { struct Edge { func draw() {} } }\nextension Line.Edge { func fill() {} }\n",
            ),
            (
                "Sources/Shop/Use.swift",
                "func one() { sheet(shown: true) { Row(id: 1) } }\nfunc two() { listing(1, at: 2) }\nfunc three() { tight(at: 2) }\nfunc four(body: (Int) -> Void) { body(1) }\nfunc five(_ c: Line.Cell) { c.show() }\nfunc six(_ c: Table.Cell) { c.show() }\nfunc seven(_ n: Name) { n.label() }\nfunc eight(_ n: Notification.Name) { n.label() }\nfunc nine(_ e: Line.Edge) { e.draw(); e.fill() }\nfunc ten() { body(1) }\n",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        ("one", &["sheet 2"][..], &["listing 3"][..]),
        ("two", &["listing 3"], &[]),
        ("three", &["tight 7"], &[]),
        ("four", &[], &["body 8"]),
        ("Hold.call", &[], &["body 8"]),
        ("five", &["show 13"], &["show 14"]),
        ("six", &["show 14"], &["show 13"]),
        ("seven", &["label 12"], &["label 15"]),
        ("eight", &["label 15"], &["label 12"]),
        ("nine", &["draw 16", "fill 17"], &[]),
        ("ten", &["body 8"], &[]),
    ] {
        let place = |member: &&str| member.replace(' ', " Sources/Shop/Decl.swift:");
        let expected: Vec<String> = expected.iter().map(place).collect();
        let absent: Vec<String> = absent.iter().map(place).collect();
        assert_members(
            &root,
            caller,
            &expected.iter().map(String::as_str).collect::<Vec<_>>(),
            &absent.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: static methods of the types around a nested one, `Self` in its constants, nested types
/// that only those around them see, and type parameters that hide a type of their name.
#[test]
fn swift_names_mean_what_their_place_sees() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-places-of-names")?;
    write(
        &root,
        &[(
            "A.swift",
            "struct Math {}\nextension Math {\n  static func format(_ a: Int, hex: Bool) -> String { \"\" }\n  func plain() {}\n  struct Add { func run() { print(format(1, hex: true)); plain() } }\n  struct Local { static let text = \"a\" ; static let more = make(info: Self.text) }\n}\nstruct Check { struct Error {} }\nextension Error { func describe() -> String { \"\" } }\nstruct Spec { struct Element { static func name(for key: Int) -> String { \"\" } ; func show() {} } }\nprotocol Flagged { static func name(for value: Self) -> String ; func show() }\nstruct Box<Value: Flagged> {\n  let value: Value\n  func one() { _ = Value.name(for: value); value.show() }\n  init<Element>(_ a: Element) where Element: Flagged { _ = Element.name(for: a); a.show() }\n  func free<Element>(_ a: Element) { _ = Element.name(for: a); a.show() }\n}\nprotocol Holder { associatedtype Element: Flagged }\nextension Holder { func held(_ a: Element) { _ = Element.name(for: a); a.show() } }\nstruct Value { static func name(for key: Int) -> String { \"\" } ; func show() {} }\nstruct Plain<Item> {}\nextension Plain where Item: Flagged { func two(_ a: Item) { _ = Item.name(for: a) } }\nfunc fail(_ error: Error) { _ = error.describe() }\nfunc typed(_ a: Check.Error) {}\n",
        )],
    )?;
    let flagged = &["name A.swift:11", "show A.swift:11"][..];
    // The types and methods that only share a name.
    let others = &["A.swift:10", "A.swift:20"][..];
    for (caller, expected, absent) in [
        ("Add.run", &["format A.swift:3"][..], &["plain"][..]),
        ("Local.more", &["text A.swift:6"], &[]),
        ("fail", &["describe A.swift:9"], &["A.swift:8"]),
        ("typed", &["Error A.swift:8"], &[]),
        ("Box.one", flagged, others),
        ("Box.init", flagged, others),
        ("Box.free", &[], &["name", "show", "A.swift:10"]),
        ("Holder.held", flagged, others),
        ("Plain.two", &["name A.swift:11"], others),
    ] {
        assert_members(&root, caller, expected, absent)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: `self`, `Self` and a type parameter reach the members of every extension and the
/// implementations of a protocol; a type that only shares the name stays apart.
#[test]
fn swift_open_receivers_reach_extensions_and_implementations() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-open-receivers")?;
    write(
        &root,
        &[(
            "A.swift",
            "enum Shade { case hidden, open }\nstruct Group<Value> {\n  init(title: String = \"\", shade: Shade = .open) {}\n  init(from a: Int) {}\n}\nextension Group {\n  func one() { self.init(shade: .hidden) }\n}\nextension Group {\n  init(shade _shade: Shade = .open) {}\n}\nenum Parsed<Value> {\n  case value(Value)\n  case other\n}\nstruct Decoy { static func value(_ a: Int) -> Decoy { Decoy() } }\nprotocol Wrapper {\n  associatedtype Value\n  init(parsed: Parsed<Value>)\n}\nextension Wrapper {\n  init(decoder: Int) {}\n  func two(a: Value) { self.init(parsed: .value(a)) }\n}\nstruct Definition {\n  struct Help { init(all: [String], help: String?) {} }\n  init(kind: Int, help: Help) {}\n}\nextension Definition {\n  init(plain: Int) {}\n  func three<Box>(box: Box.Type) where Box: Generator { self.init(kind: 1, help: .init(all: [], help: nil)) }\n}\nprotocol Generator {\n  static func out(context: Int) -> String\n  func show()\n  init(text: String)\n}\nextension Generator {\n  func four() { _ = Self.out(context: 1); self.show() }\n}\nstruct Docs: Generator {\n  static func out(context: Int) -> String { \"\" }\n  func show() {}\n  init(text: String) {}\n}\nstruct Manual: Generator {\n  static func out(context: Int) -> String { \"\" }\n  func show() {}\n  init(text: String) {}\n}\nstruct Key { init(text: String) {} ; static func out(context: Int) -> String { \"\" } }\nstruct Value { init(_ text: String) {} }\nfunc five<Key: Generator>(key: Key.Type) { _ = Key.out(context: 1) }\nfunc six<Key: CodingKey, Value>(key: Key.Type, value: Value.Type) { _ = Key(text: \"a\"); _ = Value(\"a\"); _ = Key.out(context: 1) }\n",
        )],
    )?;
    for (caller, expected, absent) in [
        // An initialiser of the type and one of another extension take the argument.
        (
            "Group.one",
            &["init A.swift:3", "init A.swift:10"][..],
            &["init A.swift:4"][..],
        ),
        // The place of an implicit member is an argument of such a call.
        (
            "Wrapper.two",
            &["value A.swift:13", "init A.swift:19"],
            &["A.swift:16", "A.swift:22"],
        ),
        (
            "Definition.three",
            &["init A.swift:26", "init A.swift:27"],
            &["A.swift:30"],
        ),
        // The requirement and what runs for it.
        (
            "Generator.four",
            &[
                "out A.swift:34",
                "out A.swift:42",
                "out A.swift:47",
                "show A.swift:35",
                "show A.swift:43",
                "show A.swift:48",
            ],
            &["A.swift:51"],
        ),
        (
            "five",
            &["out A.swift:34", "out A.swift:42", "out A.swift:47"],
            &["A.swift:51"],
        ),
        ("six", &[], &["init", "out", "Key", "Value"]),
    ] {
        assert_members(&root, caller, expected, absent)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: a local value or a closure of the type hides the function of its name where it is seen;
/// nested types behind type arguments, an alias, a subclass and the module; the types of `where`.
#[test]
fn swift_values_hide_functions_and_paths_reach_nested_types() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-paths")?;
    write(
        &root,
        &[
            (
                "Sources/App/Decl.swift",
                "func format(_ a: Int) -> String { \"\" }\nfunc maker() -> (Int) -> String { format }\nstruct Table {\n  struct Late { func l() {} }\n  enum Mode { case on, off }\n  func l() {}\n}\nstruct Other {\n  struct Late { func l() {} }\n}\nstruct Row<T> {\n  struct Edge { func e() {} }\n  enum Fault: Error { case lost(Int) }\n  func e() {}\n}\nclass Base { class Node { func n() {} } }\nclass Sub: Base { func n() {} }\ntypealias Line = Table\nextension App.Table { func appended() {} }\nstruct Names {\n  struct Element {}\n  init<S>(_ s: S) where S: Sequence, Element == S.Element {}\n}\nstruct Element {}\nstruct Alone { func equal<Element>(_ a: Element) where Element == Int {} }\nprotocol Holder { static func update(_ a: Int) }\nstruct C { static func update(_ a: Int) {} }\nstruct Hold { let format = { (a: Int) in \"\" } ; func held() { _ = format(1) } }\nfunc cut<C>(oneoneoneoneoneoneoneone: Int, twotwotwotwotwotwotwotwo: Int, threethreethreethreethreethreethreethree: Int, fourfourfourfourfourfourfourfour: Int, fivefivefivefivefivefivefivefive: Int, sixsixsixsixsixsixsixsix: Int, last: C) where C: Holder { C.update(1) }\nfunc loose<C>(oneoneoneoneoneoneoneone: Int, twotwotwotwotwotwotwotwo: Int, threethreethreethreethreethreethreethree: Int, fourfourfourfourfourfourfourfour: Int, fivefivefivefivefivefivefivefive: Int, sixsixsixsixsixsixsixsix: Int, last: C) where C: Sendable { C.update(1) }\n",
            ),
            (
                "Sources/App/Use.swift",
                "func value() { let format = maker(); _ = format(1) }\nfunc closure() { let format = { (a: Int) in \"\" } ; _ = format(1) }\nfunc guarded() { guard let format = Optional(maker()) else { return } ; _ = format(1) }\nfunc later() { if let format = Optional(maker()) { _ = format(1) } }\nfunc behind() { if let format = Optional(maker()) { print(1) } ; _ = format(2) }\nfunc own() { let format = format(2) ; print(1) }\nfunc chosen(a: Int) {\n  switch a {\n  case 1: let format = maker() ; print(1)\n  default: _ = format(2)\n  }\n}\nfunc edge(_ e: Row<Int>.Edge) { e.e() }\nfunc local() { let e: Row<Int>.Edge = Row<Int>.Edge() ; e.e() }\nfunc result() -> Row<Int>.Edge { Row<Int>.Edge() }\nfunc called() { result().e() }\nfunc fault() { do { try work() } catch Row<Int>.Fault.lost(let a) { print(a) } catch {} }\nfunc alias(_ e: Line.Late) { e.l() }\nfunc inherited(_ e: Sub.Node) { e.n() }\nfunc placed(_ t: App.Table) { t.appended() }\nfunc deep(_ t: App.Table.Late) { t.l() }\nfunc mode(_ m: Line.Mode) -> Bool { m == .on }\nextension Names { func extended(_ a: Element) {} }\n",
            ),
        ],
    )?;
    for (caller, expected, absent) in [
        ("value", &["maker 2"][..], &["format 1"][..]),
        ("closure", &[], &["format 1"]),
        ("guarded", &["maker 2"], &["format 1"]),
        ("later", &["maker 2"], &["format 1"]),
        ("Hold.held", &[], &["format 1"]),
        // Outside of the block, in its own value and in another `case` the name is the function.
        ("behind", &["format 1"], &[]),
        ("own", &["format 1"], &[]),
        ("chosen", &["format 1"], &[]),
        ("edge", &["Edge 12", "e 12"], &["e 14"]),
        ("local", &["Edge 12", "e 12"], &["e 14"]),
        ("called", &["e 12"], &["e 14"]),
        ("fault", &["Fault 13", "lost 13"], &[]),
        ("alias", &["Late 4", "l 4"], &["l 6", "Late 9", "l 9"]),
        ("inherited", &["Node 16", "n 16"], &["n 17"]),
        ("placed", &["Table 3", "appended 19"], &[]),
        ("deep", &["Late 4", "l 4"], &["l 6", "l 9"]),
        ("mode", &["Mode 5", "on 5"], &[]),
        ("Names.init", &["Element 21"], &["Element 24"]),
        ("extended", &["Element 21"], &["Element 24"]),
        ("Alone.equal", &[], &["Element 21", "Element 24"]),
        ("cut", &["update 26"], &["update 27"]),
        ("loose", &[], &["update 26", "update 27"]),
    ] {
        let place = |member: &&str| member.replace(' ', " Sources/App/Decl.swift:");
        let found: Vec<String> = targets(&root, caller)?
            .iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        for member in expected.iter().map(place) {
            assert!(
                found.contains(&member),
                "{caller} misses {member}: {found:?}"
            );
        }
        for member in absent.iter().map(place) {
            assert!(
                !found.contains(&member),
                "{caller} reaches {member}: {found:?}"
            );
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: which overload takes a member of an enum, a sum, a choice, a part of a list and what a
/// loop or condition binds; members of names in backticks and of constants in extensions.
#[test]
fn swift_forms_of_values_choose_their_overload() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-forms")?;
    write(
        &root,
        &[(
            "Sources/Shop/Rows.swift",
            "enum Mark {\n  case space(String)\n  case end\n  func `is`(_ other: Int) -> Bool { true }\n}\nprotocol Spread {}\nextension ClosedRange: Spread {}\nclass Rows {\n  func put(_ mark: Mark, at: Int) {}\n  func put(_ marks: [Mark], at: Int) {}\n  func put(_ marks: ArraySlice<Mark>, at: Int) {}\n  func cut(_ range: Range<Int>) {}\n  func cut(_ range: Spread) {}\n  func cut(_ ranges: [Spread]) {}\n  func spread(_ a: Int) -> Range<Int>? { nil }\n  func all() -> [Range<Int>] { [] }\n}\nstruct Rule {\n  init(help: String) {}\n  func apply(_ a: Int) {}\n}\nextension Rule { static let first = Rule(help: \"a\") }\nstruct Decoy {\n  func apply(_ a: Int) {}\n  func `is`(_ other: Int) -> Bool { true }\n}\nfunc split(_ a: Int) -> [Mark] { [] }\nextension Set { static func only(_ a: String) -> Set<Element> { [] } }\nclass Bags {\n  func fill(_ set: Set<Int>) {}\n  func fill(_ mark: Mark) {}\n}\n",
        )],
    )?;
    for (body, expected, absent) in [
        (
            "rows.put(.space(\"a\"), at: 1)",
            &["put 9"][..],
            &["put 10", "put 11"][..],
        ),
        (
            "rows.put([.end] + part, at: 1)",
            &["put 10"],
            &["put 9", "put 11"],
        ),
        (
            "rows.put(split(1) + [.end], at: 1)",
            &["put 10"],
            &["put 9", "put 11"],
        ),
        (
            "rows.put(flag ? [.end] : [], at: 1)",
            &["put 10"],
            &["put 9", "put 11"],
        ),
        (
            "rows.put(part.dropFirst(), at: 1)",
            &["put 11"],
            &["put 9", "put 10"],
        ),
        (
            "let made = Mark.space(\"a\")\n  rows.put(made, at: 1)",
            &["put 9"],
            &["put 10", "put 11"],
        ),
        (
            "var made = [mark]\n  rows.put(made, at: 1)",
            &["put 10"],
            &["put 9", "put 11"],
        ),
        (
            "let made = part.map { $0 }\n  rows.put(made, at: 1)",
            &["put 10"],
            &["put 9", "put 11"],
        ),
        (
            "guard let made = split(1).first else { return }\n  rows.put(made, at: 1)",
            &["put 9"],
            &["put 10", "put 11"],
        ),
        (
            "for one in rows.all().reversed() { rows.cut(one) }",
            &["cut 12"],
            &["cut 13", "cut 14"],
        ),
        (
            "guard let one = rows.spread(1) else { return }\n  rows.cut(one)",
            &["cut 12"],
            &["cut 13", "cut 14"],
        ),
        ("bags.fill(.space(\"a\"))", &["fill 31"], &["fill 30"]),
        ("bags.fill(.only(\"a\"))", &["fill 30"], &["fill 31"]),
        ("_ = mark.is(1)", &["is 4"], &["is 25"]),
        (
            "Rule.first.apply(1)",
            &["first 22", "apply 20"],
            &["apply 24"],
        ),
        // Nothing tells the type of `other`.
        (
            "rows.put(other + part, at: 1)",
            &["put 9", "put 10", "put 11"],
            &[],
        ),
    ] {
        let source = format!(
            "func run(rows: Rows, bags: Bags, mark: Mark, part: ArraySlice<Mark>, flag: Bool) {{\n  {body}\n}}\n"
        );
        write(&root, &[("Sources/Shop/Use.swift", &source)])?;
        let found: Vec<String> = targets(&root, "run")?
            .iter()
            .map(|target| target.replace("Sources/Shop/Rows.swift:", ""))
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        for member in expected {
            assert!(
                found.iter().any(|one| one == member),
                "{body} misses {member}: {found:?}"
            );
        }
        for member in absent {
            assert!(
                !found.iter().any(|one| one == member),
                "{body} reaches {member}: {found:?}"
            );
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Swift: a long signature keeps no types; a new type of its parameter reaches the unchanged
/// file that calls it.
#[test]
fn swift_long_signatures_keep_their_parameter_types_up_to_date() -> TestResult {
    let root = support::exclusive_dir("receiver-swift-long-signature")?;
    write(
        &root,
        &[
            (
                "Sources/Shop/Mark.swift",
                "enum Mark { case word(String) }\nenum Zone {\n  case word(String)\n}\n",
            ),
            (
                "Sources/Shop/Use.swift",
                "func run() {\n  open(mark: .word(\"a\"))\n}\n",
            ),
        ],
    )?;
    for (kind, expected) in [("Mark", "word 1"), ("Zone", "word 3"), ("Mark", "word 1")] {
        let text = "\"a value that makes the signature long\"";
        let source = format!(
            "func open(first: String = {text}, second: String = {text}, third: String = {text}, mark: {kind}? = nil) {{}}\n"
        );
        write(&root, &[("Sources/Shop/Open.swift", &source)])?;
        let found: Vec<String> = targets(&root, "run")?
            .iter()
            .filter(|target| target.starts_with("word"))
            .map(|target| target.replace("Sources/Shop/Mark.swift:", ""))
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        assert_eq!(found, [expected], "{kind}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: aliases, `show`, local functions, cascades, fields and values of calls.
#[test]
fn dart_values_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-values")?;
    write(
        &root,
        &[
            (
                "lib/shop.dart",
                "class Row {\n  Row();\n  Row.named(int a);\n  void sell(int a) {}\n  void _hide() {}\n}\nclass Store {\n  final Row row = Row();\n  Future<Row> load() async => row;\n  Store add(int a) => this;\n}\nvoid open(int a) {}\nvoid close() {}\n",
            ),
            (
                "lib/other.dart",
                "class Row { void sell(int a) {} }\nvoid open(int a) {}\nvoid close() {}\n",
            ),
        ],
    )?;
    let alias = "import 'shop.dart' as shop;\nimport 'other.dart';\n";
    let shown = "import 'shop.dart' show Store, close;\nimport 'other.dart' hide close;\n";
    for (imports, body, expected) in [
        (
            alias,
            "shop.open(1); open(2);",
            &["open lib/other.dart:2", "open lib/shop.dart:12"][..],
        ),
        (
            shown,
            "close(); open(1);",
            &["close lib/shop.dart:13", "open lib/other.dart:2"],
        ),
        (
            shown,
            "final r = await Store().load(); r.sell(1);",
            &["load lib/shop.dart:9", "sell lib/shop.dart:4"],
        ),
        (
            alias,
            "final r = shop.Row.named(1); r.sell(1);",
            &["named lib/shop.dart:3", "sell lib/shop.dart:4"],
        ),
        (shown, "Store()..add(1)..add(2);", &["add lib/shop.dart:10"]),
        (shown, "store.row.sell(1);", &["sell lib/shop.dart:4"]),
        (
            shown,
            "const Store().add(1).add(2);",
            &["add lib/shop.dart:10"],
        ),
        (shown, "void inner() {} inner();", &["inner lib/use.dart:4"]),
    ] {
        let source = format!("{imports}Future<void> run(Store store) async {{\n  {body}\n}}\n");
        write(&root, &[("lib/use.dart", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .filter(|target| !target.starts_with("shop"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: an extension type owns its members; a name of any length leads to its class.
#[test]
fn dart_extension_types_own_their_members() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-extension-types")?;
    let long = "Block_".repeat(16);
    let bind = format!(
        "class Raw {{ void go() {{}} }}\nextension type Cond._(Raw raw) implements Raw {{\n  Cond.of(this.raw) {{\n    isA(raw);\n  }}\n  static bool isA(Raw a) => true;\n  static Cond make() => Cond.of(Raw());\n}}\nextension type Lock._(Raw raw) implements Raw {{\n  factory Lock() => Lock.of(Raw());\n  Lock.of(this.raw) {{\n    isA(raw);\n  }}\n  static bool isA(Raw a) => true;\n}}\nclass {long} {{\n  static void open() {{}}\n}}\nvoid opens() {{\n  {long}.open();\n}}\nvoid inherits(Cond cond) {{\n  cond.go();\n}}\n"
    );
    write(
        &root,
        &[
            ("lib/bind.dart", &bind),
            (
                "lib/use.dart",
                "import 'bind.dart' as bind;\nvoid locks() {\n  bind.Lock();\n}\n",
            ),
        ],
    )?;
    assert_members(
        &root,
        "Cond.of",
        &["isA :6"],
        &["isA lib/bind.dart:14", "isA :14"],
    )?;
    assert_members(
        &root,
        "Lock.of",
        &["isA :14"],
        &["isA lib/bind.dart:6", "isA :6"],
    )?;
    assert_members(
        &root,
        "Cond.make",
        &["of lib/bind.dart:3"],
        &["lib/bind.dart:11"],
    )?;
    assert_members(&root, "opens", &["open lib/bind.dart:17"], &[])?;
    assert_members(&root, "inherits", &["go lib/bind.dart:1"], &[])?;
    // A constructor names the class it creates, also behind the alias of an import.
    assert_members(
        &root,
        "locks",
        &["Lock lib/bind.dart:9"],
        &["lib/bind.dart:10"],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: two blocks of one function each have a local function of the same name.
#[test]
fn dart_local_functions_belong_to_their_block() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-local-functions")?;
    write(
        &root,
        &[(
            "lib/a.dart",
            "void each(void Function() body) {}\nvoid run(bool ready) {\n  each(() {\n    void load() {}\n    each(() => load());\n  });\n  each(() {\n    void load() {}\n    void save() {}\n  });\n  if (ready) {\n    void save() {}\n    save();\n  }\n}\nvoid load() {}\nvoid outside() {\n  load();\n}\nvoid falls() {\n  {\n    void load() {}\n  }\n  load();\n}\n",
        )],
    )?;
    assert_members(
        &root,
        "run",
        &["load lib/a.dart:4", "save lib/a.dart:12"],
        &[
            "load lib/a.dart:8",
            "save lib/a.dart:9",
            "load lib/a.dart:16",
        ],
    )?;
    assert_members(
        &root,
        "outside",
        &["load lib/a.dart:16"],
        &["load lib/a.dart:4"],
    )?;
    assert_members(
        &root,
        "falls",
        &["load lib/a.dart:16"],
        &["load lib/a.dart:22"],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: members of extensions, classes behind an alias, the library in front of `this`.
#[test]
fn dart_extensions_add_members_to_their_type() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-extensions")?;
    write(
        &root,
        &[
            (
                "lib/shop.dart",
                "class Row {\n  Row.of(int a);\n  static Row make() => Row.of(1);\n  void body() {}\n}\nclass Wide extends Row {\n  Wide() : super.of(1);\n}\nextension RowParts on Row {\n  void extra() {\n    body();\n  }\n  Row next() => this;\n}\nclass Other {\n  Other.of(int a);\n}\nextension OtherParts on Other {\n  void extra() {}\n}\nclass Twice {}\nextension One on Twice {\n  void both() {}\n}\nextension Two on Twice {\n  void both() {}\n}\n",
            ),
            (
                "lib/use.dart",
                "import 'shop.dart' as shop;\nvoid adds(shop.Row row) {\n  row.extra();\n}\nvoid inherits(shop.Wide wide) {\n  wide.next().extra();\n}\nvoid names() {\n  shop.Row.of(1);\n}\nvoid makes() {\n  final row = shop.Row.make();\n  row.extra();\n}\nvoid unknown(shop.Twice twice) {\n  twice.both();\n}\n",
            ),
            (
                "lib/order.dart",
                "class Base {\n  void up() {}\n  void only() {}\n}\nvoid up() {}\nclass Sub extends Base {\n  void run() {\n    up();\n    only();\n  }\n}\n",
            ),
        ],
    )?;
    let extra = &["extra lib/shop.dart:10"][..];
    let wrong = &["lib/shop.dart:19", "lib/shop.dart:16"][..];
    assert_members(&root, "adds", extra, wrong)?;
    assert_members(
        &root,
        "inherits",
        &["next lib/shop.dart:13", extra[0]],
        wrong,
    )?;
    assert_members(&root, "names", &["of lib/shop.dart:2"], wrong)?;
    assert_members(&root, "makes", &["make lib/shop.dart:3", extra[0]], wrong)?;
    assert_members(&root, "RowParts.extra", &["body lib/shop.dart:4"], &[])?;
    assert_members(&root, "unknown", &[], &["both"])?;
    let order = &["up lib/order.dart:5", "only lib/order.dart:3"];
    assert_members(&root, "Sub.run", order, &["up lib/order.dart:2"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Dart: elements by index, casts, names with `$`, external functions and parts of a library.
#[test]
fn dart_elements_casts_and_parts_reach_their_members() -> TestResult {
    let root = support::exclusive_dir("receiver-dart-elements")?;
    write(
        &root,
        &[
            (
                "lib/row.dart",
                "part 'one.dart';\npart 'two.dart';\nclass Row {\n  const Row();\n  void sell() {}\n  static Row make(int a) => Row();\n  static Row make$1(int a) => Row();\n}\nclass Other {\n  void sell() {}\n}\nexternal Row load(int id);\nclass A {\n  static final Map<int, Row> _all = {};\n  void first() {\n    _all[1]!.sell();\n  }\n}\nclass B {\n  static final Map<int, Other> _all = {};\n  void second() {\n    _all[1]!.sell();\n  }\n  void third(Object rows) {\n    final _all = pick();\n    _all[1].sell();\n  }\n}\nvoid casts(Object value) {\n  (value as Other).sell();\n}\nvoid dollars() {\n  final row = Row.make$1(1);\n  row.sell();\n}\nvoid loads() {\n  load(1).sell();\n}\nvoid constant() {\n  const Row().sell();\n}\nvoid mixed(Object a, Object b) {\n  (a ?? b as Other).sell();\n}\n",
            ),
            ("lib/one.dart", "part of 'row.dart';\nvoid _help() {}\n"),
            (
                "lib/two.dart",
                "part of 'row.dart';\nvoid asks() {\n  _help();\n}\n",
            ),
        ],
    )?;
    let (row, other) = ("sell lib/row.dart:5", "sell lib/row.dart:10");
    assert_members(&root, "A.first", &[row], &[other])?;
    // A local variable of unknown type takes the name of the field in this class.
    assert_members(&root, "B.second", &[], &[row])?;
    assert_members(&root, "B.third", &[], &[row, other])?;
    assert_members(&root, "casts", &[other], &[row])?;
    assert_members(
        &root,
        "dollars",
        &["make$1 lib/row.dart:7", row],
        &["make lib/row.dart:6", other],
    )?;
    assert_members(&root, "loads", &["load lib/row.dart:12", row], &[other])?;
    assert_members(&root, "constant", &[row], &[other])?;
    assert_members(&root, "mixed", &[], &[row, other])?;
    assert_members(&root, "asks", &["_help lib/one.dart:2"], &[])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Zig: a file with fields is a type, a function can return one, a value carries the type of the
/// call behind it, and a function belongs to the container it stands in.
#[test]
fn zig_values_reach_their_functions() -> TestResult {
    let root = support::exclusive_dir("receiver-zig-values")?;
    write(
        &root,
        &[
            (
                "src/pool.zig",
                "pub fn Pool(comptime T: type) type {\n    return struct {\n        items: []T,\n        const Self = @This();\n        pub fn init(a: usize) !Self {\n            return .{ .items = undefined };\n        }\n        pub fn stop(self: *Self) void {}\n    };\n}\npub const Conn = struct {\n    pub fn stop(self: *Conn) void {}\n    pub fn make() !Conn {\n        return .{};\n    }\n};\npub const Bytes = Pool(u8);\n",
            ),
            (
                "src/Server.zig",
                "const Server = @This();\nconst p = @import(\"pool.zig\");\npub const Conn = p.Conn;\nconn: *Conn,\npub fn start(a: usize) !Server {\n    return undefined;\n}\npub fn stop(server: *Server) void {}\n",
            ),
        ],
    )?;
    for (body, expected) in [
        (
            "var a = try p.Pool(u8).init(1); a.stop();",
            &["init src/pool.zig:5", "stop src/pool.zig:8"][..],
        ),
        (
            "var a = try p.Bytes.init(1); defer a.stop();",
            &["init src/pool.zig:5", "stop src/pool.zig:8"],
        ),
        (
            "var a = try Server.start(1); a.stop();",
            &["start src/Server.zig:5", "stop src/Server.zig:8"],
        ),
        (
            "const a: Server = try .start(1); a.conn.stop();",
            &["start src/Server.zig:5", "stop src/pool.zig:12"],
        ),
        (
            "const a = try Server.Conn.make(); a.stop();",
            &["make src/pool.zig:13", "stop src/pool.zig:12"],
        ),
        ("for (rows) |*row| row.stop();", &["stop src/pool.zig:12"]),
        (
            "if (find()) |one| one.stop();",
            &["find src/use.zig:3", "stop src/Server.zig:8"],
        ),
    ] {
        let source = format!(
            "const p = @import(\"pool.zig\");\nconst Server = @import(\"Server.zig\");\nfn find() ?*Server {{ return null; }}\npub fn run(rows: []p.Conn) !void {{\n    {body}\n}}\n"
        );
        write(&root, &[("src/use.zig", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Zig: a name for a path is followed from file to file and into types, `@This()` has any name,
/// a union has functions, and a type inside of another one hides nothing outside.
#[test]
fn zig_names_lead_through_other_names() -> TestResult {
    let root = support::exclusive_dir("receiver-zig-names")?;
    write(
        &root,
        &[
            (
                "src/request.zig",
                "const Self = @This();\npub const Request = struct {\n    url: u8,\n    pub const State = Self.State;\n    pub fn path(self: *Request) u8 {\n        return 1;\n    }\n};\npub const State = struct {\n    pos: u8,\n    pub fn init(a: u8) Request.State {\n        return .{ .pos = a };\n    }\n    pub fn parse(self: *State) bool {\n        return true;\n    }\n};\n",
            ),
            (
                "src/config.zig",
                "pub const Config = struct {\n    port: u16,\n    pub fn count(self: *const Config) u32 {\n        return 1;\n    }\n};\npub const Address = extern union {\n    any: u8,\n    pub fn initIp4(port: u16) !Address {\n        return undefined;\n    }\n    pub fn len(self: Address) u32 {\n        return 1;\n    }\n};\n",
            ),
            (
                "src/lib.zig",
                "const request = @import(\"request.zig\");\npub const Request = request.Request;\npub const Config = @import(\"config.zig\").Config;\npub const Address = @import(\"config.zig\").Address;\npub fn Server(comptime H: type) type {\n    return struct {\n        handler: H,\n        pub fn init(a: u8) void {}\n    };\n}\n",
            ),
            (
                "src/bind.zig",
                "pub const Interface = struct { a: u8 };\npub fn Bind(T: type) type {\n    return struct {\n        endpoint: *T,\n        const Bound = @This();\n        pub fn unwrap(interface: *Interface) *Bound {\n            return undefined;\n        }\n        pub fn on(interface: *Interface) !void {\n            var self: *Bound = Bound.unwrap(interface);\n            try self.handle(1);\n        }\n        pub fn handle(self: *Bound, r: u8) !void {}\n    };\n}\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("_ = conn.state.parse();", &["parse src/request.zig:14"][..]),
        ("_ = Request.State.init(1);", &["init src/request.zig:11"]),
        (
            "_ = lib.Request.State.init(1);",
            &["init src/request.zig:11"],
        ),
        ("_ = r.path();", &["path src/request.zig:5"]),
        ("_ = config.count();", &["count src/config.zig:3"]),
        (
            "const a = try lib.Address.initIp4(1); _ = a.len();",
            &["initIp4 src/config.zig:9", "len src/config.zig:12?"],
        ),
    ] {
        let source = format!(
            "const lib = @import(\"lib.zig\");\nconst Config = lib.Config;\nconst Request = lib.Request;\nconst Conn = struct {{ state: Request.State }};\npub fn run(conn: *Conn, r: *Request, config: *const Config) !void {{\n    {body}\n}}\nconst Other = struct {{\n    const Config = struct {{ size: u8 }};\n}};\n"
        );
        write(&root, &[("src/use.zig", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    assert_members(
        &root,
        "Bind.on",
        &["unwrap src/bind.zig:6", "handle src/bind.zig:13"],
        &[],
    )?;
    // `@This()` under any name inside of another type, of a struct without a name, and of a file.
    write(
        &root,
        &[
            (
                "src/pools.zig",
                "const Pool = struct {\n    const Owner = @This();\n    pub fn load(self: *Owner) void {}\n    pub const Item = struct {\n        pub fn load(self: *Item) void {}\n        pub fn run(owner: *Owner) void {\n            owner.load();\n        }\n        pub fn own(self: *Item) void {\n            self.load();\n        }\n    };\n    pub fn sort(self: *Owner) void {\n        run(struct {\n            const Ctx = @This();\n            pub fn load(c: Ctx) void {}\n            pub fn less(c: Ctx) void {\n                c.load();\n            }\n        });\n    }\n};\n",
            ),
            (
                "src/space.zig",
                "const Self = @This();\npub fn load() void {}\npub const Item = struct {\n    pub fn load(self: *Item) void {}\n    pub fn third() void {\n        Self.load();\n    }\n};\n",
            ),
        ],
    )?;
    assert_members(
        &root,
        "Item.run",
        &["load src/pools.zig:3"],
        &["load src/pools.zig:5"],
    )?;
    assert_members(
        &root,
        "Item.own",
        &["load src/pools.zig:5"],
        &["load src/pools.zig:3"],
    )?;
    assert_members(
        &root,
        "less",
        &[],
        &["load src/pools.zig:3", "load src/pools.zig:5"],
    )?;
    assert_members(
        &root,
        "third",
        &["load src/space.zig:2"],
        &["load src/space.zig:4"],
    )?;
    // Two types of one name, and a field that names the type around its own.
    write(
        &root,
        &[
            (
                "src/tree.zig",
                "pub const Tree = struct {\n    const Node = struct {\n        const Me = @This();\n        pub fn load(self: *Me) void {}\n        const Iter = struct {\n            pub fn load(self: *Iter) void {}\n            pub fn treeRun(n: *Me) void {\n                n.load();\n            }\n        };\n    };\n};\npub const List = struct {\n    const Node = struct {\n        const Me = @This();\n        pub fn load(self: *Me) void {}\n        const Iter = struct {\n            pub fn load(self: *Iter) void {}\n            pub fn listRun(n: *Me) void {\n                n.load();\n            }\n        };\n    };\n};\n",
            ),
            (
                "src/queue.zig",
                "pub fn Queue(comptime T: type) type {\n    return struct {\n        const Self = @This();\n        n: T,\n        pub fn grow(self: *Self) void {}\n        pub const Reader = struct {\n            q: *Self,\n            pub fn grow(self: *Reader) void {}\n            pub fn field(self: *Reader) void {\n                self.q.grow();\n            }\n        };\n        pub const Writer = struct {\n            const Self = @This();\n            next: *Self,\n            pub fn grow(self: *Writer) void {}\n            pub fn own(self: *Writer) void {\n                self.next.grow();\n            }\n        };\n    };\n}\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("treeRun", "load src/tree.zig:4"),
        ("listRun", "load src/tree.zig:16"),
        ("Reader.field", "grow src/queue.zig:5"),
        ("Writer.own", "grow src/queue.zig:16"),
    ] {
        let found: Vec<String> = targets(&root, caller)?
            .into_iter()
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The root file of a module in `build.zig` decides what an import of its name reaches.
#[test]
fn a_remapped_zig_module_reaches_its_new_root() -> TestResult {
    let root = support::exclusive_dir("receiver-zig-module")?;
    let row = "pub const Row = struct {\n    pub fn sell(self: *Row) void {}\n};\n";
    write(
        &root,
        &[
            ("src/a.zig", row),
            ("src/b.zig", &format!("\n{row}")),
            (
                "src/main.zig",
                "const Row = @import(\"shop\").Row;\npub fn run(row: *Row) void {\n    row.sell();\n}\n",
            ),
        ],
    )?;
    for (file, expected) in [
        ("a", "sell src/a.zig:2"),
        ("b", "sell src/b.zig:3"),
        ("a", "sell src/a.zig:2"),
    ] {
        let build = format!(
            "pub fn build(b: *std.Build) void {{\n    _ = b.addModule(\"shop\", .{{ .root_source_file = b.path(\"src/{file}.zig\") }});\n}}\n"
        );
        write(&root, &[("build.zig", &build)])?;
        let found = targets(&root, "run")?;
        let sold: Vec<&String> = found
            .iter()
            .filter(|target| target.starts_with("sell"))
            .collect();
        assert_eq!(sold, [expected], "{file}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Elixir and Erlang: a function is its name and its number of arguments, wherever it is called,
/// piped into, captured or brought along by `use`.
#[test]
fn beam_calls_reach_the_function_with_their_arguments() -> TestResult {
    let root = support::exclusive_dir("receiver-beam")?;
    write(
        &root,
        &[
            (
                "lib/store.ex",
                "defmodule Shop.Store do\n  defmacro __using__(_) do\n    quote do\n      import Shop.Tools\n    end\n  end\n  def save(<<?,, rest::binary>>), do: rest\n  def save(%{id: id} = row, opts), do: {id, row, opts}\n  # Without options.\n  def save(row, nil), do: row\n  def save(row, a, b), do: {row, a, b}\n  defp hide(row), do: row\nend\ndefmodule Shop.Tools do\n  def tool(row), do: row\n  def save(row), do: row\nend\n",
            ),
            (
                "src/bank.erl",
                "-module(bank).\n-export([pay/1, pay/2, all/1]).\npay(<<$,, Rest/binary>>) -> Rest.\npay(Req=#{id := Id}, N) -> {Req, Id, N};\n%% Nothing to pay.\npay(_, 0) -> ok.\nall(L) -> lists:foreach(fun pay/1, L), lists:foldl(fun bank:pay/2, 0, L).\nboth(R) -> pay(R, \"),\").\n",
            ),
        ],
    )?;
    let run = |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let mut found: Vec<String> = targets(&root, name)?
            .into_iter()
            .filter(|target| !target.starts_with(|ch: char| ch.is_ascii_uppercase()))
            .collect();
        found.sort();
        found.dedup();
        Ok(found)
    };
    for (head, body, expected) in [
        (
            "alias Shop.Store",
            "row |> Store.save(1)",
            &["save lib/store.ex:8"][..],
        ),
        (
            "alias Shop.Store, as: S",
            "S.save(~s(a, b), fn a, b -> {a, b} end, [1, 2])",
            &["save lib/store.ex:11"],
        ),
        (
            "alias Shop.Store",
            "Enum.map(row, &Store.save/1)",
            &["save lib/store.ex:7"],
        ),
        ("alias Shop.Store", "Store.hide(row)", &[]),
        ("use Shop.Store", "tool(row)", &["tool lib/store.ex:15"]),
        ("import Shop.Tools", "save(row)", &["save lib/store.ex:16"]),
        ("import Shop.Tools", "save(row, 1, 2, 3)", &[]),
    ] {
        let source =
            format!("defmodule Shop.Use do\n  {head}\n  def run(row) do\n    {body}\n  end\nend\n");
        write(&root, &[("lib/use.ex", &source)])?;
        assert_eq!(run("Shop.Use.run")?, expected, "{head}: {body}");
    }
    assert_eq!(run("all")?, ["pay src/bank.erl:3", "pay src/bank.erl:4"]);
    assert_eq!(run("both")?, ["pay src/bank.erl:4"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Elixir: functions that `use` writes into a module, several modules of one alias and delegates.
#[test]
fn elixir_modules_offer_what_they_use_and_delegate() -> TestResult {
    let root = support::exclusive_dir("receiver-elixir-use")?;
    write(
        &root,
        &[
            (
                "lib/repo.ex",
                "defmodule Shop.Repo do\n  defmacro __using__(opts) do\n    quote do\n      use Shop.Base\n\n      def insert(row, opts \\\\ []) do\n        {row, opts}\n      end\n    end\n  end\nend\ndefmodule Shop.Base do\n  defmacro __using__(_) do\n    quote do\n      def stop(row), do: row\n    end\n  end\nend\ndefmodule Shop.Other do\n  defmacro __using__(_) do\n    quote do\n      def insert(row), do: row\n      def drop(row), do: row\n    end\n  end\nend\n",
            ),
            (
                "lib/own.ex",
                "defmodule Shop.Own do\n  use Shop.Repo\n  def keep(row), do: row\nend\ndefmodule Shop.Kinds.Row do\n  def load(row), do: row\nend\ndefmodule Shop.Kinds.Cell do\n  def load(row), do: row\nend\n",
            ),
        ],
    )?;
    let (row, cell) = ("load lib/own.ex:6", "load lib/own.ex:9");
    for (head, call, expected) in [
        (
            "alias Shop.Own",
            "Own.insert(1)",
            &["insert lib/repo.ex:6"][..],
        ),
        ("alias Shop.Own", "Own.stop(1)", &["stop lib/repo.ex:15"]),
        ("alias Shop.Own", "Own.keep(1)", &["keep lib/own.ex:3"]),
        // `Shop.Own` does not use `Shop.Other`.
        ("alias Shop.Own", "Own.drop(1)", &[]),
        ("alias Shop.Kinds.{Row, Cell}", "Cell.load(1)", &[cell]),
        (
            "alias Shop.Kinds.{\n    # the first\n    Row,\n    Cell\n  }",
            "Row.load(1)",
            &[row],
        ),
        ("@moduledoc \"alias Shop.Kinds.{Row}\"", "Row.load(1)", &[]),
    ] {
        let source = format!(
            "defmodule Shop.Use do\n  {head}\n  def run(row) do\n    {call}\n  end\n  defdelegate fetch(row), to: Shop.Kinds.Row, as: :load\nend\n"
        );
        write(&root, &[("lib/use.ex", &source)])?;
        let found: Vec<String> = targets(&root, "Shop.Use.run")?
            .into_iter()
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .collect();
        assert_eq!(found, expected, "{head}: {call}");
    }
    assert_members(&root, "Shop.Use.fetch", &[row], &[cell])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Elixir: `use` in a macro brings its functions along, `use` behind the macro does not. Only the
/// ends of the macro move, the file that calls stays as it is.
#[test]
fn elixir_uses_of_a_macro_stay_up_to_date() -> TestResult {
    let root = support::exclusive_dir("receiver-elixir-use-update")?;
    write(
        &root,
        &[
            (
                "lib/base.ex",
                "defmodule Shop.Base do\n  defmacro __using__(_) do\n    quote do\n      def basic(row), do: row\n    end\n  end\nend\n",
            ),
            (
                "lib/repo.ex",
                "defmodule Shop.Repo do\n  use Shop.Store\nend\n",
            ),
            (
                "lib/user.ex",
                "defmodule Shop.User do\n  def go(row), do: Shop.Repo.basic(row)\nend\n",
            ),
        ],
    )?;
    let head = "defmodule Shop.Store do\n  defmacro __using__(_) do\n    quote do\n      :ok\n";
    let inside = format!("{head}\n      use Shop.Base\n    end\n  end\nend\n");
    let behind = format!("{head}    end end end\nuse Shop.Base\n");
    let brought = "basic lib/base.ex:4";
    for (store, expected) in [
        (&inside, &[brought][..]),
        (&behind, &[]),
        (&inside, &[brought]),
    ] {
        write(&root, &[("lib/store.ex", store)])?;
        let found: Vec<String> = targets(&root, "Shop.User.go")?
            .into_iter()
            .filter(|target| target.starts_with("basic"))
            .collect();
        assert_eq!(found, expected, "{store}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Elixir and Erlang: an escaped backslash in a long head is a character and no default.
#[test]
fn long_beam_heads_keep_backslash_characters_apart_from_defaults() -> TestResult {
    let root = support::exclusive_dir("receiver-beam-backslash")?;
    let long = "a_name_that_makes_the_head_of_this_function_longer_than_the_part_that_is_kept";
    let elixir = format!(
        "defmodule Shop.Text do\n  def escape(<<?\\\\, ?,, rest::bits>>, %{{{long}: first}}, \"\\\\, (\", {long}, five), do: {{rest, first, five}}\n  def escape(a, b, c, d), do: {{a, b, c, d}}\n  def fill(%{{{long}: first}}, {long}_too, opts \\\\ [mark: ?\\\\]), do: {{first, opts}}\n  def fill(a), do: a\n  def four(a), do: escape(a, 1, 2, 3)\n  def five(a), do: escape(a, 1, 2, 3, 4)\n  def two(a), do: fill(a, 1)\nend\n"
    );
    let erlang = format!(
        "-module(text).\n-export([one/1, both/1]).\nquote([$\\\\ | Rest], #{{{long} := First}}, $\\\\, {{$\", {long}}}) -> {{Rest, First}}.\nquote(A, B, C) -> {{A, B, C}}.\none(A) -> quote(A, 1, 2).\nboth(A) -> quote(A, 1, 2, 3).\n"
    );
    write(
        &root,
        &[("lib/text.ex", &elixir), ("src/text.erl", &erlang)],
    )?;
    for (caller, right, wrong) in [
        ("four", "escape lib/text.ex:3", "escape lib/text.ex:2"),
        ("five", "escape lib/text.ex:2", "escape lib/text.ex:3"),
        ("two", "fill lib/text.ex:4", "fill lib/text.ex:5"),
        ("one", "quote src/text.erl:4", "quote src/text.erl:3"),
        ("both", "quote src/text.erl:3", "quote src/text.erl:4"),
    ] {
        assert_members(&root, caller, &[right], &[wrong])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Erlang and Elixir: a head too long to keep still tells how many arguments it takes.
#[test]
fn long_beam_heads_keep_their_number_of_arguments() -> TestResult {
    let root = support::exclusive_dir("receiver-beam-long")?;
    let fields = (0..12)
        .map(|index| format!("field_number_{index} := F{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let keys = (0..12)
        .map(|index| format!("field_number_{index}: f{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let erlang = format!(
        "-module(bank).\n-export([one/1, two/1]).\npay(#{{{fields}}}) -> ok.\npay(State = #{{{fields}}}, Id) -> {{State, Id}}.\none(R) -> pay(R).\ntwo(R) -> pay(R, 1).\n"
    );
    let elixir = format!(
        "defmodule Shop.Long do\n  def save(%{{{keys}}} = row, opts \\\\ [a: 1, b: 2]), do: {{row, opts}}\n  def save(a, b, c), do: {{a, b, c}}\n  def first(x), do: save(x)\n  def second(x), do: save(x, 1)\n  def third(x), do: save(x, 1, 2)\nend\n"
    );
    write(
        &root,
        &[("src/bank.erl", &erlang), ("lib/long.ex", &elixir)],
    )?;
    for (caller, right, wrong) in [
        ("one", "pay src/bank.erl:3", "pay src/bank.erl:4"),
        ("two", "pay src/bank.erl:4", "pay src/bank.erl:3"),
        (
            "Shop.Long.first",
            "save lib/long.ex:2",
            "save lib/long.ex:3",
        ),
        (
            "Shop.Long.second",
            "save lib/long.ex:2",
            "save lib/long.ex:3",
        ),
        (
            "Shop.Long.third",
            "save lib/long.ex:3",
            "save lib/long.ex:2",
        ),
    ] {
        assert_members(&root, caller, &[right], &[wrong])?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `-include_lib` names the application first, which is the directory of the project.
#[test]
fn an_erlang_library_header_is_followed() -> TestResult {
    let root = support::exclusive_dir("receiver-erlang-library")?;
    write(
        &root,
        &[
            ("src/shop.app.src", "{application, shop, []}.\n"),
            ("include/row.hrl", "-define(LIMIT, 5).\n"),
            (
                "src/a.erl",
                "-module(a).\n-include_lib(\"shop/include/row.hrl\").\nrun() -> ?LIMIT.\n",
            ),
            (
                "src/b.erl",
                "-module(b).\n-include_lib(\"other/include/row.hrl\").\nstop() -> ?LIMIT.\n",
            ),
        ],
    )?;
    assert_eq!(targets(&root, "run")?, ["LIMIT include/row.hrl:1"]);
    assert!(targets(&root, "stop")?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: values carry the class of `new` through methods, instance variables and blocks; constants
/// follow the modules around them; an opened class is one class.
#[test]
fn ruby_values_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-values")?;
    write(
        &root,
        &[
            (
                "lib/row.rb",
                "module Shop\n  class Row\n    module Helpers\n      def low; end\n    end\n    include Shop::Row::Helpers\n    def initialize(a)\n    end\n    def sell(a, *b); end\n    def pos=(a); end\n    def GET; end\n  end\nend\n",
            ),
            (
                "lib/other.rb",
                "module Shop\n  class Other\n    module Helpers\n      def low; end\n    end\n    def sell(a); end\n    def GET; end\n    def store; end\n    def pos=(a); end\n  end\nend\n",
            ),
            (
                "lib/store.rb",
                "module Shop\n  class Store\n    def initialize\n      @row = Row.new(1)\n    end\n    def load(a)\n      Row.new(a)\n    ensure\n      a.close\n    end\n    def get(a) load(a) end\n    def each_row\n      yield Row.new(1)\n    end\n    def keep\n      @row.sell(1)\n    end\n    private\n    def check(a); end\n  end\nend\n",
            ),
            (
                "lib/store_more.rb",
                "module Shop\n  class Store\n    def more\n      check(1)\n    end\n    def sell(a)\n      super\n    end\n  end\nend\n",
            ),
        ],
    )?;
    for (body, expected) in [
        (
            "Shop::Store.new.get(1).sell 1, 2",
            &["get lib/store.rb:11", "sell lib/row.rb:9"][..],
        ),
        (
            "row = Shop::Store.new.\n    load(1)\n  row.low",
            &["load lib/store.rb:6", "low lib/row.rb:4"],
        ),
        (
            "store = Shop::Store.new\n  store.each_row { |row| row.sell(1) }",
            &["each_row lib/store.rb:12", "sell lib/row.rb:9"],
        ),
        (
            "store = Shop::Store.new\n  store.each_row do |row|\n    row.pos += 1\n  end",
            &["each_row lib/store.rb:12", "pos= lib/row.rb:10"],
        ),
        ("row = Shop::Row.new(1)\n  row.GET", &["GET lib/row.rb:11"]),
        (
            "Shop::Store.new.send(:check, 1)",
            &["check lib/store.rb:19"],
        ),
    ] {
        let source = format!("def run\n  {body}\nend\n");
        write(&root, &[("lib/use.rb", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.starts_with("Row ") && !target.starts_with("Store "))
            .filter(|target| !target.starts_with("Shop "))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    assert_eq!(targets(&root, "keep")?, ["sell lib/row.rb:9?"]);
    assert_eq!(targets(&root, "more")?, ["check lib/store.rb:19"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a name alone means the own object, the one of its block, or a class below.
#[test]
fn ruby_names_alone_reach_their_object() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-names")?;
    write(
        &root,
        &[
            (
                "lib/shop.rb",
                "module Shop
  class Builder
    def initialize(&block)
      instance_eval(&block)
    end
    def use(a); end
  end
  class Other
    def use(a); end
    def stamp(a); end
  end
  module Dsl
    def halt!(code)
      ready?(code)
    end
  end
  class Api
    extend Dsl
    def self.ready?(a); end
  end
  class Base
    def check_all
      check!(1)
      step
      @rows ||= rows_of
      total = 1
      [total]
    end
    def check!(a); end
    def step; end
    def rows_of; end
    def total; end
  end
  class Child < Base
    def check!(a); end
  end
end
",
            ),
            (
                "lib/label.rb",
                "class Label\n  def label(a); end\nend\nclass Tag\n  attr_reader :label\nend\n",
            ),
            (
                "bench/client.rb",
                "class Client\n  def fetch_page(a); end\nend\n",
            ),
            (
                "spec/api/one_spec.rb",
                "describe 'one' do
  def build(a); end
  def first_one
    build(1)
  end
  def self.serve(a); end
end
describe 'two' do
  def build(a); end
  def second_one
    build(2)
  end
end
",
            ),
            (
                "lib/use.rb",
                "def in_builder
  Shop::Builder.new do
    use 1
  end
end
def in_class
  Class.new(Shop::Api) do
    halt! 1
  end
end
def in_route
  get '/' do
    halt! 1
    fetch_page 1
    label 1
  end
end
def in_loop
  api.serve(1)
  rows.each do |row|
    stamp(row)
  end
end
",
            ),
        ],
    )?;
    let show = |name: &str| targets(&root, name);
    assert_members(
        &root,
        "in_builder",
        &["use lib/shop.rb:6?"],
        &["use lib/shop.rb:9"],
    )?;
    assert_members(&root, "in_class", &["halt! lib/shop.rb:13?"], &[])?;
    assert_members(
        &root,
        "in_route",
        &["halt! lib/shop.rb:13?"],
        &["fetch_page", "label"],
    )?;
    assert_members(&root, "in_loop", &[], &["stamp", "serve"])?;
    assert_eq!(show("first_one")?, ["build spec/api/one_spec.rb:2"]);
    assert_eq!(show("second_one")?, ["build spec/api/one_spec.rb:9"]);
    assert_eq!(show("halt!")?, ["ready? lib/shop.rb:19?"]);
    let all = show("check_all")?;
    for expected in [
        "check! lib/shop.rb:29?",
        "check! lib/shop.rb:35?",
        "step lib/shop.rb:30",
        "rows_of lib/shop.rb:31",
    ] {
        assert!(
            all.iter().any(|line| line == expected),
            "{expected}: {all:?}"
        );
    }
    assert!(
        !all.iter().any(|line| line.starts_with("total ")),
        "{all:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a list of names that the source spells out declares one method for each.
#[test]
fn ruby_lists_of_names_declare_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-made")?;
    write(
        &root,
        &[(
            "lib/shop.rb",
            "class Shop
  VERBS = %i[fetch store].freeze
  %i[before after].each do |name|
    define_method name do |&block|
      block
    end
  end
  VERBS.each { |verb| define_method(\"#{verb}_row\") { verb } }
  { needed: true, wanted: false }.each do |name, value|
    define_method(name) { value }
  end
  def self.setting(*keys)
    keys.each do |key|
      define_method(key) { key }
      define_method(:\"#{key}=\") { |value| value }
    end
  end
  setting :color,
          :size_of
  OTHER.each { |verb| define_method(verb.downcase) { verb } }
  def run
    before(1)
    fetch_row(1)
    needed(1)
    color
    self.size_of = 1
    value(1)
    verb(1)
    fetch(1)
  end
end
",
        )],
    )?;
    assert_members(
        &root,
        "run",
        &[
            "before lib/shop.rb:4",
            "fetch_row lib/shop.rb:8",
            "needed lib/shop.rb:10",
            "color lib/shop.rb:14",
            "size_of= lib/shop.rb:15",
        ],
        &["value ", "verb ", "fetch "],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// RSpec: `described_class`, `subject` and `let` tell the class of a receiver, each in its group.
#[test]
fn rspec_groups_type_their_subjects() -> TestResult {
    let root = support::exclusive_dir("receiver-rspec")?;
    write(
        &root,
        &[
            (
                "lib/shop.rb",
                "module Shop
  class Row
    def self.open(a); end
    def sell(a); end
  end
  class Other
    def self.open(a); end
    def sell(a); end
  end
  module Dsl
    def halt!(a); end
  end
  module Rows
    def sell(a); end
  end
end
",
            ),
            (
                "spec/shop_spec.rb",
                "describe Shop::Row do
  def opens
    described_class.open(1)
  end
  context 'one' do
    def first_sale
      item.sell(1)
    end
    let(:item) do
      described_class.new
    end
  end
  context 'two' do
    let(:item) { Class.new(Shop::Other).new }
    def second_sale
      item.sell(1)
    end
  end
  context 'three' do
    subject { mixed }
    let(:mixed) do
      Class.new do
        extend Shop::Dsl
        extend Shop::Rows
      end
    end
    def third_sale
      subject.halt!(1)
      subject.sell(1)
    end
  end
end
",
            ),
            (
                "spec/plain_spec.rb",
                "describe Shop::Row do
  def plain_sale
    subject.sell(1)
  end
end
",
            ),
        ],
    )?;
    let show = |name: &str| targets(&root, name);
    assert_members(
        &root,
        "opens",
        &["open lib/shop.rb:3"],
        &["open lib/shop.rb:7"],
    )?;
    assert_members(
        &root,
        "first_sale",
        &["sell lib/shop.rb:4?"],
        &["sell lib/shop.rb:8"],
    )?;
    assert_members(
        &root,
        "plain_sale",
        &["sell lib/shop.rb:4?"],
        &["sell lib/shop.rb:8"],
    )?;
    let third = show("third_sale")?;
    assert!(
        third.iter().any(|line| line == "halt! lib/shop.rb:11?"),
        "{third:?}"
    );
    assert!(
        third.iter().any(|line| line == "sell lib/shop.rb:14?"),
        "{third:?}"
    );
    assert_members(
        &root,
        "second_sale",
        &["sell lib/shop.rb:8?"],
        &["sell lib/shop.rb:4"],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a module means its own object, a constant names an owner, a block its own parameter.
#[test]
fn ruby_owners_and_parameters_stay_apart() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-owners")?;
    write(
        &root,
        &[
            (
                "lib/request.rb",
                "module Shop
  class Request
    module Env
      def set_header(name, value); end
    end
    module Helpers
      def session
        fetch(1) do |key|
          set_header 'a', key
        end
      end
      def own_session
        self.set_header('a', 1)
      end
    end
    include Env
    include Helpers
  end
  class Response
    def set_header(name, value); end
  end
  class Row
    def go; end
    def run; end
  end
  class Other
    def go; end
    def run; end
  end
  class Api
    def self.name_it(a); end
  end
  module Dsl
    def halt!(a); end
  end
  class Endpoint
    include Dsl
    def halts; end
  end
  class Proxy
    def self.method_missing(name, ...); end
  end
  class Deep
    def hand_over(a, b); end
    def label(a); end
  end
end
",
            ),
            ("test/yaml_fix.rb", "def YAML.load_row(a)\n  a\nend\n"),
            (
                "test/spec_yaml.rb",
                "require_relative 'yaml_fix'
def loads_rows
  YAML.load_row(1)
end
def loads_nothing
  load_row(1)
  unknown.load_row(1)
end
",
            ),
            (
                "test/spec_dsl.rb",
                "describe Shop::Dsl do
  let(:shared) do
    Module.new do
      extend Shop::Api::Dsl
      halt! 1
    end
  end
  let(:mixed) { Class.new { extend Shop::Dsl } }
  def mixed_calls
    mixed.halts
    Shop::Api.halt!(1)
  end
  let(:proxy) { Shop::Proxy }
  let(:api) { Shop::Api }
  def handed
    proxy.hand_over(1, 2)
    proxy.label
    api.hand_over(1, 2)
  end
end
",
            ),
            (
                "lib/use.rb",
                "def two_blocks
  Shop::Row.new.tap { |x| x.go }; Shop::Other.new.tap { |x| x.run }
end
def one_line
  a = Shop::Row.new; a.go; a = Shop::Other.new; a.run
end
def hidden
  row = Shop::Row.new
  others.each { |row| row.go }
  row.run
end
",
            ),
        ],
    )?;
    let show = |name: &str| targets(&root, name);
    assert_members(
        &root,
        "session",
        &["set_header lib/request.rb:4?"],
        &["set_header lib/request.rb:20"],
    )?;
    assert_members(
        &root,
        "own_session",
        &["set_header lib/request.rb:4?"],
        &["set_header lib/request.rb:20"],
    )?;
    assert_eq!(show("loads_rows")?, ["load_row test/yaml_fix.rb:1?"]);
    assert_members(&root, "loads_nothing", &[], &["load_row"])?;
    assert_members(&root, "mixed_calls", &[], &["halts", "halt!"])?;
    assert_eq!(show("handed")?, ["hand_over lib/request.rb:44?"]);
    for (caller, right, wrong) in [
        (
            "two_blocks",
            ["go lib/request.rb:23", "run lib/request.rb:28"],
            ["go lib/request.rb:27", "run lib/request.rb:24"],
        ),
        (
            "one_line",
            ["go lib/request.rb:23", "run lib/request.rb:28"],
            ["go lib/request.rb:27", "run lib/request.rb:24"],
        ),
        (
            "hidden",
            ["run lib/request.rb:24", "run lib/request.rb:24"],
            ["go lib/request.rb", "run lib/request.rb:28"],
        ),
    ] {
        assert_members(&root, caller, &right, &wrong)?;
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a base class of very many classes is no search for each of its calls.
#[test]
fn ruby_calls_below_a_large_base_class_stay_cheap() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-large-base")?;
    let source = |classes: usize| {
        let calls: String = (0..300)
            .map(|call| format!("  def call_{call}\n    ready_now(1)\n  end\n"))
            .collect();
        let below: String = (0..classes)
            .map(|class| format!("class Row{class} < Base\n  def other_{class}; end\nend\n"))
            .collect();
        format!("class Base\n{calls}end\n{below}class Ready < Base\n  def ready_now(a); end\nend\n")
    };
    write(&root, &[("lib/few.rb", &source(20))])?;
    assert_eq!(targets(&root, "call_7")?, ["ready_now lib/few.rb:964?"]);
    write(&root, &[("lib/few.rb", &source(6_000))])?;
    let started = std::time::Instant::now();
    assert_eq!(targets(&root, "call_7")?, [""; 0]);
    let elapsed = started.elapsed();
    assert!(elapsed.as_secs() < 20, "{elapsed:?}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: every folder of the project can hold its classes; a script needs a `require`.
#[test]
fn ruby_calls_reach_classes_outside_of_lib() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-folders")?;
    write(
        &root,
        &[
            (
                "src/row.rb",
                "class Row\n  def sell_everything(a); end\nend\n",
            ),
            (
                "bin/run.rb",
                "class Runner\n  def start_running(a); end\nend\ndef from_bin(row)\n  row.sell_everything(1)\nend\n",
            ),
            (
                "test/row_test.rb",
                "require_relative '../src/row'\ndef from_test(row)\n  row.sell_everything(1)\n  row.start_running(1)\nend\n",
            ),
            (
                "test/run_test.rb",
                "require_relative '../bin/run'\ndef from_required(row)\n  row.start_running(1)\nend\n",
            ),
        ],
    )?;
    assert_eq!(
        targets(&root, "from_bin")?,
        ["sell_everything src/row.rb:2?"]
    );
    assert_eq!(
        targets(&root, "from_test")?,
        ["sell_everything src/row.rb:2?"]
    );
    assert_eq!(
        targets(&root, "from_required")?,
        ["start_running bin/run.rb:2?"]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: what a method yields, or gives back through a local, counts for the callers of an
/// existing index as well.
#[test]
fn ruby_values_of_other_files_stay_up_to_date() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-update")?;
    write(
        &root,
        &[
            (
                "lib/rows.rb",
                "class Row\n  def self.load(a) = Row.new(a)\n  def sell; end\nend\nclass Cell\n  def self.load(a) = Cell.new(a)\n  def sell; end\nend\n",
            ),
            (
                "lib/use.rb",
                "def yields_one\n  Maker.new.build do |made|\n    made.sell\n  end\nend\ndef gives_one\n  Maker.new.pick.sell\nend\n",
            ),
        ],
    )?;
    for (class, line) in [("Row", 3), ("Cell", 7), ("Row", 3)] {
        let maker = format!(
            "class Maker\n  def build\n    yield {class}.new(1)\n  end\n  def pick\n    row = {class}.load(1)\n    row\n  end\nend\n"
        );
        write(&root, &[("lib/maker.rb", &maker)])?;
        let expected = format!("sell lib/rows.rb:{line}");
        for caller in ["yields_one", "gives_one"] {
            let found: Vec<String> = targets(&root, caller)?
                .into_iter()
                .filter(|target| target.starts_with("sell "))
                .map(|target| target.trim_end_matches('?').to_owned())
                .collect();
            assert_eq!(found, [expected.as_str()], "{caller} {class}");
        }
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a constant of another file names methods, and a class hands on what another one has.
#[test]
fn ruby_names_of_other_files_declare_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-lists")?;
    write(
        &root,
        &[
            (
                "lib/names.rb",
                "module Shop
  PATCH = 'PATCH'
  VERBS = [Rack::GET, PATCH, 'Close', Rack::VERSION].freeze
end
",
            ),
            (
                "lib/api.rb",
                "module Shop
  class Instance
    class << self
      Shop::VERBS.each do |verb|
        define_method(verb.downcase) do |*args, &block|
          route(verb, args, &block)
        end
      end
      def route(verb, args, &block)
        Endpoint.new(verb, args, &block)
      end
      def prefix(a); end
    end
  end
  class Endpoint
    def initialize(verb, args, &block)
      @run = self.class.keep(block)
    end
    def self.keep(block)
      define_method :run, block
    end
    def halt!(a); end
  end
  class Api
    class << self
      def remake
        @target = build
        (target.methods - Class.methods).each do |name|
          define_singleton_method(name) { |*args, &block| add(name, args, block) }
        end
      end
      def target
        @target
      end
      def build
        Class.new(Shop::Instance)
      end
    end
  end
  class Other
    def halt!(a); end
    def prefix(a); end
    def get(a); end
  end
end
",
            ),
            (
                "lib/use.rb",
                "def in_api
  Class.new(Shop::Api) do
    prefix 'a'
    get '/' do
      halt! 1
    end
    patch '/'
    close 1
    version 1
  end
end
def in_other
  Class.new(Shop::Endpoint) do
    prefix 'a'
  end
end
",
            ),
        ],
    )?;
    assert_members(
        &root,
        "in_api",
        &[
            "prefix lib/api.rb:12?",
            "get lib/api.rb:5?",
            "patch lib/api.rb:5?",
            "close lib/api.rb:5?",
            "halt! lib/api.rb:22?",
        ],
        &[
            "halt! lib/api.rb:41",
            "prefix lib/api.rb:42",
            "get lib/api.rb:43",
            "version ",
        ],
    )?;
    assert_members(&root, "in_other", &[], &["prefix lib/api.rb:12"])?;
    // Another list of the other file, on the index that is there.
    let names = "module Shop\n  VERBS = %w[Get Open].freeze\nend\n";
    write(&root, &[("lib/names.rb", names)])?;
    assert_members(
        &root,
        "in_api",
        &["get lib/api.rb:5?"],
        &["close ", "patch "],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a block runs on the object that its method names, else where it stands.
#[test]
fn ruby_blocks_run_where_their_method_says() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-blocks")?;
    write(
        &root,
        &[(
            "lib/table.rb",
            "class Table
  def build(a, &block)
    instance_exec(a, &block)
  end
  def fill(&)
    Cell.new(&)
  end
  def walk(&block)
    @cells.each(&block)
  end
  def stamp(a); end
end
class Cell
  def initialize(&block)
    build_with(block)
  end
  def build_with(block)
    instance_eval(&block)
  end
  def stamp(a); end
end
class Page
  def stamp(a); end
  def builds
    table = Table.new
    table.build(1) do
      stamp(1)
    end
  end
  def fills
    table = Table.new
    table.fill do
      stamp(1)
    end
  end
  def walks
    table = Table.new
    table.walk do
      stamp(1)
    end
  end
end
",
        )],
    )?;
    assert_members(
        &root,
        "builds",
        &["stamp lib/table.rb:11?"],
        &["stamp lib/table.rb:23", "stamp lib/table.rb:20"],
    )?;
    assert_members(
        &root,
        "fills",
        &["stamp lib/table.rb:20?"],
        &["stamp lib/table.rb:23", "stamp lib/table.rb:11"],
    )?;
    assert_members(
        &root,
        "walks",
        &["stamp lib/table.rb:23"],
        &["stamp lib/table.rb:11", "stamp lib/table.rb:20"],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a module knows the values that the modules beside it hold.
#[test]
fn ruby_modules_call_what_their_class_has() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-beside")?;
    write(
        &root,
        &[(
            "lib/api.rb",
            "class Store
  def save_all(a); end
end
class Other
  def save_all(a); end
end
module Settings
  def settings
    return @settings if @settings

    @settings = Store.new
    @settings
  end
  def reset(a)
    @settings = a
  end
  def mixed
    @mixed
  end
  def set_mixed
    @mixed = Store.new
    @mixed = Other.new
  end
end
module Routing
  def route(a)
    settings.save_all(a)
  end
  def route_mixed(a)
    mixed.save_all(a)
  end
end
class Api
  include Settings
  include Routing
end
",
        )],
    )?;
    assert_members(
        &root,
        "route",
        &["save_all lib/api.rb:2?"],
        &["save_all lib/api.rb:5"],
    )?;
    assert_members(&root, "route_mixed", &[], &["save_all"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a class with a `new` of its own calls it; `new` alone and `Row[..]` make an object.
#[test]
fn ruby_classes_make_their_objects() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-new")?;
    write(
        &root,
        &[(
            "lib/row.rb",
            "module Frozen
  def new(*args)
    super.freeze
  end
end
class Row
  extend Frozen
  def sell_all; end
end
class Plain
  def self.of(*items)
    new.take_all(items)
  end
  def self.[](*items) = of(*items)
  def self.take_all(a); end
  def take_all(a); end
  def sell_all; end
end
def makes_row
  Row.new
end
def makes_plain
  Plain.new
end
def sells_plain
  plain = Plain['a' => 1].freeze
  plain.sell_all
end
def sells_unknown
  row = ROWS['a']
  row.sell_all
end
def on_object
  plain = Plain.new
  plain.take_all(1)
end
def on_class
  kind = Plain
  kind.take_all(1)
end
",
        )],
    )?;
    for (caller, own, other) in [("on_object", 16, 15), ("on_class", 15, 16)] {
        assert_members(
            &root,
            caller,
            &[&format!("take_all lib/row.rb:{own}")],
            &[&format!("take_all lib/row.rb:{other}")],
        )?;
    }
    assert_members(&root, "makes_row", &["new lib/row.rb:2?"], &[])?;
    assert_members(&root, "makes_plain", &[], &["new "])?;
    assert_members(
        &root,
        "of",
        &["take_all :16"],
        &["take_all :15", "take_all lib/row.rb:15"],
    )?;
    assert_members(
        &root,
        "sells_plain",
        &["sell_all lib/row.rb:17"],
        &["sell_all lib/row.rb:8"],
    )?;
    assert_members(&root, "sells_unknown", &[], &["sell_all"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: `alias` declares a method, which calls the first one.
#[test]
fn ruby_second_names_are_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-alias")?;
    write(
        &root,
        &[(
            "lib/row.rb",
            "class Row
  def load(a, b); end
  alias fetch_row load
  alias_method :take_row, :load
  alias $row_out $stdout
  def run
    fetch_row(1, 2)
    take_row(1, 2)
  end
end
class Cell
  def take_row(a, b); end
end
def on_row
  Row.new.take_row(1, 2)
end
",
        )],
    )?;
    assert_members(
        &root,
        "run",
        &["fetch_row lib/row.rb:3", "take_row lib/row.rb:4"],
        &["take_row lib/row.rb:12"],
    )?;
    assert_members(&root, "Row.take_row", &["load :2"], &[])?;
    assert_members(
        &root,
        "on_row",
        &["take_row lib/row.rb:4"],
        &["take_row lib/row.rb:12"],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a module that a class or RSpec gets from outside counts, the latter for tests alone.
#[test]
fn ruby_mixes_in_from_outside() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-outside")?;
    write(
        &root,
        &[
            (
                "lib/row.rb",
                "module Extra
  def pack_all(a); end
end
class Row
end
class Other
  def pack_all(a); end
end
Row.include(Extra)
def packs
  Row.new.pack_all(1)
end
def posts
  post_text(1)
end
",
            ),
            (
                "spec/support/helpers.rb",
                "module Helpers
  def post_text(a); end
end
RSpec.configure do |config|
  config.include Helpers
end
",
            ),
            (
                "spec/row_spec.rb",
                "describe Row do
  def posting
    post_text(1)
  end
end
",
            ),
        ],
    )?;
    assert_members(
        &root,
        "packs",
        &["pack_all lib/row.rb:2"],
        &["pack_all lib/row.rb:7"],
    )?;
    assert_members(
        &root,
        "posting",
        &["post_text spec/support/helpers.rb:2?"],
        &[],
    )?;
    assert_members(&root, "posts", &[], &["post_text"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Ruby: a helper in some block of the file is meant before one of another file.
#[test]
fn ruby_helpers_of_the_file_come_first() -> TestResult {
    let root = support::exclusive_dir("receiver-ruby-near")?;
    write(
        &root,
        &[
            (
                "lib/user.rb",
                "class User
  def current_user(a); end
end
",
            ),
            (
                "spec/one_spec.rb",
                "describe 'one' do
  subject do
    helpers do
      def current_user(a); end
    end
  end
  def in_one
    get '/' do
      current_user 1
    end
  end
end
",
            ),
            (
                "spec/two_spec.rb",
                "describe 'two' do
  before do
    helpers do
      def current_user(a); end
    end
  end
  after do
    helpers do
      def current_user(a); end
    end
  end
  def in_two
    get '/' do
      current_user 1
    end
  end
end
",
            ),
        ],
    )?;
    assert_members(
        &root,
        "in_one",
        &["current_user spec/one_spec.rb:4?"],
        &["current_user lib/user.rb:2"],
    )?;
    assert_members(&root, "in_two", &[], &["current_user"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// PHP: documented types, elements of a collection, results of calls and tests type a receiver.
#[test]
fn php_values_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-php-values")?;
    write(
        &root,
        &[
            (
                "src/Row.php",
                "<?php\nnamespace Shop;\nclass Row implements Sells {\n    use Sold;\n    public function sell(int $a): static { return $this; }\n}\n",
            ),
            (
                "src/Sells.php",
                "<?php\nnamespace Shop;\ninterface Sells { public function sold(): bool; }\n",
            ),
            (
                "src/Sold.php",
                "<?php\nnamespace Shop;\ntrait Sold { public function sold(): bool { return true; } }\n",
            ),
            (
                "src/Other.php",
                "<?php\nnamespace Shop;\nclass Other {\n    public function sell(int $a) {}\n    public function sold() {}\n}\n",
            ),
            (
                "src/Store.php",
                "<?php\nnamespace Shop;\nclass Store {\n    /** @var Row|null */\n    protected $last;\n    protected static ?Row $one = null;\n    public static function make(): static { return new static(); }\n    /** @return Row */\n    public function load($id) {}\n}\n",
            ),
        ],
    )?;
    for (body, expected) in [
        (
            "foreach ($rows as $k => $row) { $row->sell(1); }",
            &["sell src/Row.php:5"][..],
        ),
        (
            "foreach ($this->kept as $row) { $row->sell(1); }",
            &["sell src/Row.php:5"],
        ),
        ("$this->kept['a']->sell(1);", &["sell src/Row.php:5"]),
        ("$this->last?->sell(1);", &["sell src/Row.php:5"]),
        (
            "static::$one->sell(1)->sold();",
            &["sell src/Row.php:5", "sold src/Sold.php:3"],
        ),
        (
            "$row = Store::make()->load(1);\n        $row->sell(1);",
            &[
                "load src/Store.php:9",
                "make src/Store.php:7",
                "sell src/Row.php:5",
            ],
        ),
        (
            "if ($x instanceof Row) { $x->sell(1); }",
            &["sell src/Row.php:5"],
        ),
        (
            "if (!$x instanceof Row) { return; }\n        $x->sell(1);",
            &["sell src/Row.php:5"],
        ),
        (
            "/** @var Row $y */\n        $y = make();\n        $y->sell(1);",
            &["sell src/Row.php:5"],
        ),
        ("(new Row)->sold();", &["sold src/Sold.php:3"]),
        ("$z->sell(1);", &[]),
    ] {
        let source = format!(
            "<?php\nnamespace Shop;\nclass Sub extends Store {{\n    /** @var array<string, Row> */\n    private array $kept = [];\n    /**\n     * @param list<Row> $rows\n     */\n    public function run(array $rows, $x) {{\n        {body}\n    }}\n}}\n"
        );
        write(&root, &[("src/Sub.php", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// PHP: a check or a documented parameter names the class of a value, as far as it holds.
#[test]
fn php_checks_name_the_class_of_a_value() -> TestResult {
    let root = support::exclusive_dir("receiver-php-checks")?;
    write(
        &root,
        &[(
            "src/Nodes.php",
            "<?php\nnamespace Shop;\nabstract class Node {\n    public function up(): ?Node { return null; }\n}\nclass Row extends Node {\n    public function sell(): int { return 1; }\n}\nclass Cell extends Node {\n    public function sell(): int { return 2; }\n}\n",
        )],
    )?;
    let row = "sell src/Nodes.php:7";
    let cell = "sell src/Nodes.php:10";
    let up = "up src/Nodes.php:4";
    for (body, expected) in [
        ("$told->sell();", &[row][..]),
        ("$vague->up();", &[up]),
        (
            "$this->assertInstanceOf(Row::class, $node);\n$node->sell();",
            &[row],
        ),
        ("\\assert($node instanceof Row);\n$node->sell();", &[row]),
        (
            "if (! ($up = $node->up()) instanceof Row) {\nreturn;\n}\n$up->sell();",
            &[row, up],
        ),
        (
            "if (($up = $node->up()) instanceof Row) {\n$up->sell();\n}",
            &[row, up],
        ),
        (
            "if (! $node instanceof Row || $node->sell() > 1) {\nreturn;\n}",
            &[row],
        ),
        ("return $node instanceof Row && $node->sell() > 1;", &[row]),
        ("return $node instanceof Row\n? $node->sell() : 0;", &[row]),
        (
            "if ($this->held instanceof Row) {\n$this->held->sell();\n}",
            &[row],
        ),
        (
            "if ($node instanceof Row || $node instanceof Cell) {\n$node->sell();\n}",
            &[cell, row],
        ),
        // A class outside of the project hides nothing.
        (
            "if ($row instanceof \\Countable) {\n$row->sell();\n}",
            &[row],
        ),
        // Nothing is known here.
        (
            "if ($node instanceof Row || $any) {\n$node->sell();\n}",
            &[],
        ),
        (
            "if (! $node instanceof Row && $any) {\nreturn;\n}\n$node->sell();",
            &[],
        ),
        (
            "if ($any) {\n\\assert($node instanceof Row);\n}\n$node->sell();",
            &[],
        ),
        (
            "if (! $any instanceof Row) {\n$any = 1;\n}\n$any->sell();",
            &[],
        ),
        // A field holds what it held until a call may change it.
        (
            "if ($this->held instanceof Row) {\nchange($this->held->sell(), $this);\n}",
            &[row],
        ),
        (
            "$this->assertInstanceOf(Row::class, $this->held);\n$this->assertSame(1, 1);\n$this->held->sell();",
            &[row],
        ),
        (
            "if ($this->held instanceof Row) {\n$this->change();\n$this->held->sell();\n}",
            &[],
        ),
        (
            "if ($this->held instanceof Row) {\nchange($this);\n$this->held->sell();\n}",
            &[],
        ),
        (
            "if ($this->held instanceof Row) {\nparent::change();\n$this->held->sell();\n}",
            &[],
        ),
        (
            "if ($this->held instanceof Row) {\nreturn fn () => $this->held->sell();\n}",
            &[],
        ),
        // The second round of a loop.
        (
            "\\assert($this->held instanceof Row);\nwhile ($any) {\n$this->held->sell();\n$this->change();\n}",
            &[],
        ),
        (
            "\\assert($any instanceof Row);\nwhile ($row) {\n$any->sell();\n$any = $any[0];\n}",
            &[],
        ),
        (
            "\\assert($any instanceof Row);\n$any = $any[0];\n$any->sell();",
            &[],
        ),
        // The class of `instanceof` stands in a property.
        ("if ($any instanceof self::$kind) {\n$any->sell();\n}", &[]),
        // A comparison with `true` or `false` turns a check around, any other tells nothing.
        (
            "if ($any instanceof Row === true) {\n$any->sell();\n}",
            &[row],
        ),
        (
            "if (false === ($any instanceof Row)) {\nreturn;\n}\n$any->sell();",
            &[row],
        ),
        (
            "if (true !== $any instanceof Row) {\nreturn;\n}\n$any->sell();",
            &[row],
        ),
        (
            "if (! ($any instanceof Row == FALSE)) {\n$any->sell();\n}",
            &[row],
        ),
        (
            "if ($any instanceof Row === false) {\n$any->sell();\n}",
            &[],
        ),
        (
            "if (false === ($any instanceof Row)) {\n$any->sell();\n}",
            &[],
        ),
        ("if (true !== $any instanceof Row) {\n$any->sell();\n}", &[]),
        (
            "if ($any instanceof Row === $row->is()) {\n$any->sell();\n}",
            &[],
        ),
        (
            "if ($row->is() != $any instanceof Row) {\nreturn;\n}\n$any->sell();",
            &[],
        ),
        ("return ! $any instanceof Row xor $any->sell();", &[]),
        (
            "if (! $any instanceof Row || $any instanceof Cell) {\nreturn;\n}\n$any->sell();",
            &[row],
        ),
        // Another branch of a `switch` was not checked.
        (
            "switch ($row) {\ncase 1:\nif (! $any instanceof Row) {\nreturn;\n}\n$any->sell();\nbreak;\n}",
            &[row],
        ),
        (
            "\\assert($any instanceof Row);\nswitch ($row) {\ncase 1:\nbreak;\ndefault:\n$any->sell();\n}",
            &[row],
        ),
        (
            "switch ($row) {\ncase 1:\nif (! $any instanceof Row) {\nreturn;\n}\nbreak;\ncase 2:\n$any->sell();\n}",
            &[],
        ),
        // Nor was what stands behind a branch without braces.
        (
            "if ($row)\nif (! $any instanceof Row) return;\n$any->sell();",
            &[],
        ),
        (
            "foreach ($row as $one)\nif (! $any instanceof Row) continue;\n$any->sell();",
            &[],
        ),
        (
            "if ($row) \\assert($any instanceof Row);\n$any->sell();",
            &[],
        ),
        (
            "if ($row)\n$this->assertInstanceOf(Row::class, $any);\n$any->sell();",
            &[],
        ),
        (
            "if ($row):\nif (! $any instanceof Row) {\nreturn;\n}\nendif;\n$any->sell();",
            &[],
        ),
        (
            "if ($row):\n\\assert($any instanceof Row);\nelse:\n$any->sell();\nendif;",
            &[],
        ),
        (
            "if ($row):\n\\assert($any instanceof Row);\n$any->sell();\nendif;",
            &[row],
        ),
    ] {
        let source = format!(
            "<?php\nnamespace Shop;\nclass Page {{\n    private Node $held;\n    /**\n     * @param Row $told\n     * @param TNode $vague\n     */\n    public function run(Node $node, Node $told, Node $vague, Row $row, $any) {{\n{body}\n    }}\n}}\n"
        );
        write(&root, &[("src/Page.php", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target.starts_with(|ch: char| ch.is_ascii_lowercase()))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// PHP: a name keeps its class until it gets a new value, and only in its own function.
#[test]
fn php_names_keep_their_class_in_their_function() -> TestResult {
    let root = support::exclusive_dir("receiver-php-names")?;
    write(
        &root,
        &[(
            "src/Rows.php",
            "<?php\nnamespace Shop;\nclass Row { public function show(): int { return 1; } }\nclass Cell { public function show(): int { return 2; } }\n",
        )],
    )?;
    let row = "show src/Rows.php:3";
    let cell = "show src/Rows.php:4";
    let checked = "\\assert($a instanceof Row);\n";
    for (body, expected) in [
        // New values nobody states, for a check and for a typed parameter.
        (
            "[$a, $typed] = pair();\n$a->show();\n$typed->show();",
            &[][..],
        ),
        ("list($b, $a) = pair();\n$a->show();", &[]),
        (
            "['x' => $a, 'y' => [$typed]] = pair();\n$a->show();\n$typed->show();",
            &[],
        ),
        ("foreach ($rows as [$a, $b]) {\n$a->show();\n}", &[]),
        (
            "foreach ($rows as $b => ['x' => $a]) {\n$a->show();\n}",
            &[],
        ),
        ("foreach ($rows as $typed) {\n$typed->show();\n}", &[]),
        ("global $b, $a;\n$a->show();", &[]),
        (
            "static $a = null, $typed;\n$a->show();\n$typed->show();",
            &[],
        ),
        ("$b = [1, &$a];\nchange($b);\n$a->show();", &[]),
        ("unset($b, $a);\n$a->show();", &[]),
        (
            "try {\nchange();\n} catch (\\A | \\B $a) {\n$a->show();\n}",
            &[],
        ),
        ("$typed = $rows[0];\n$typed->show();", &[]),
        // An index, a key and the other side are read.
        ("[$rows[$a]] = pair();\n$a->show();", &[row]),
        ("[$a => $b] = pair();\n$a->show();", &[row]),
        ("$b = [$a];\n$a->show();", &[row]),
        ("$rows[0] = $typed;\n$typed->show();", &[row]),
        (
            "/** @var Cell $typed */\nforeach ($rows as $typed) {\n$typed->show();\n}",
            &[cell],
        ),
        // Inner functions have their own names.
        (
            "return array_map(function ($a) {\nreturn $a->show();\n}, $rows);",
            &[],
        ),
        (
            "return array_map(function ($typed) {\nreturn $typed->show();\n}, $rows);",
            &[],
        ),
        ("return array_map(fn ($a) => $a->show(), $rows);", &[]),
        ("return function () {\nreturn $a->show();\n};", &[]),
        (
            "return new class {\npublic function go($a) {\nreturn $a->show();\n}\n};",
            &[],
        ),
        (
            "return array_map(function (Cell $a) {\nreturn $a->show();\n}, $rows);",
            &[cell],
        ),
        (
            "return function () use ($b, $a) {\nreturn $a->show();\n};",
            &[row],
        ),
        ("return fn ($b) => $a->show();", &[row]),
        // What an inner function binds ends with it.
        (
            "array_map(function (Row $b) {\nreturn 1;\n}, $rows);\n$b->show();",
            &[],
        ),
        (
            "array_map(function () {\n$b = new Row();\nreturn 1;\n}, $rows);\n$b->show();",
            &[],
        ),
        (
            "array_map(function (Cell $a) {\nreturn 1;\n}, $rows);\n$typed->show();",
            &[row],
        ),
        // A new value ends with the block that leaves, and no other branch sees it.
        (
            "if ($rows) {\n[$a, $b] = pair();\nreturn $a;\n}\n$a->show();",
            &[row],
        ),
        (
            "if ($rows) {\n$typed = $rows[0];\nreturn $typed;\n}\n$typed->show();",
            &[row],
        ),
        (
            "foreach ($rows as $b) {\nif ($b) {\n$typed = null;\ncontinue;\n}\n$typed->show();\n}",
            &[row],
        ),
        (
            "if ($rows) {\nunset($a);\nreturn 1;\n} else {\n$a->show();\n}",
            &[row],
        ),
        (
            "if ($rows) {\n$a = $rows[0];\n} else {\n$a->show();\n}",
            &[row],
        ),
        (
            "while ($rows) {\nif ($b) {\n$a = $rows[0];\nreturn 1;\n}\n$a->show();\n}",
            &[row],
        ),
        (
            "switch ($rows) {\ncase 1:\n$typed = $rows[0];\nbreak;\ncase 2:\n$typed->show();\n}",
            &[row],
        ),
        (
            "if ($rows) {\n$a = $rows[0];\n} else {\nreturn;\n}\n$a->show();",
            &[],
        ),
        (
            "while ($rows) {\nif ($b) {\n$typed = $rows[0];\nbreak;\n}\n}\n$typed->show();",
            &[],
        ),
        (
            "while ($rows) {\n$a->show();\n$a = $rows[0];\n}\nreturn 1;",
            &[],
        ),
        (
            "switch ($rows) {\ncase 1:\n$typed = $rows[0];\nbreak;\n}\n$typed->show();",
            &[],
        ),
        // A value built from the name keeps its class.
        ("$typed = $typed ?? new Row();\n$typed->show();", &[row]),
        ("$typed = $typed ?: new Row();\n$typed->show();", &[row]),
        (
            "$typed = $rows ? $typed : new Row();\n$typed->show();",
            &[row],
        ),
        ("$typed = clone $typed;\n$typed->show();", &[row]),
        (
            "if ($rows) {\n$typed = null;\n}\nif ($typed) {\n$typed->show();\n}",
            &[row],
        ),
        (
            "$typed = $typed ?? new Cell();\n$typed->show();",
            &[row, cell],
        ),
        ("$typed = $rows ?? new Cell($typed);\n$typed->show();", &[]),
        // A static property is no local name.
        ("self::$b = new Row();\n$b->show();", &[]),
        ("$b = new self::$kinds[1](2);\n$b->show();", &[]),
    ] {
        let source = format!(
            "<?php\nnamespace Shop;\nclass Page {{\n    public static $b;\n    public static array $kinds = [];\n    public function run($a, Row $typed, $b, $rows, Row $default = null) {{\n{checked}{body}\n    }}\n}}\n"
        );
        write(&root, &[("src/Page.php", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target.starts_with("show"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    // A function sees no name of the file, a default of a parameter keeps its type.
    write(
        &root,
        &[
            (
                "src/Page.php",
                "<?php\nnamespace Shop;\n$top = new Row();\nfunction uses_top($top) {\n    return $top->show();\n}\nfunction optional(?Row $row = null) {\n    return $row->show();\n}\n",
            ),
            (
                "src/Made.php",
                "<?php\nnamespace Shop;\nclass Made {\n    public static array $kinds = [];\n    public static string $model = '';\n    public function kinds() { return new self::$kinds[1](2); }\n    public function model() { return new static::$model(1); }\n}\n",
            ),
        ],
    )?;
    assert_members(&root, "uses_top", &[], &["show"])?;
    assert_members(&root, "optional", &[row], &["?"])?;
    assert_members(&root, "Made.kinds", &[], &["Made"])?;
    assert_members(&root, "Made.model", &[], &["Made"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// PHP: objects of the own class, `self` of a trait, exceptions of the project and long chains.
#[test]
fn php_objects_of_the_own_class_and_chains_are_followed() -> TestResult {
    let root = support::exclusive_dir("receiver-php-own")?;
    write(
        &root,
        &[
            (
                "src/BadValue.php",
                "<?php\nnamespace Shop\\Exception;\nclass InvalidArgumentException extends \\InvalidArgumentException {}\n",
            ),
            (
                "src/Rows.php",
                "<?php\nnamespace Shop;\nuse Shop\\Exception\\InvalidArgumentException;\ntrait Finds {\n    public static function find(int $a): self { return new self(); }\n}\nclass Store {\n    use Finds;\n    public function open(): int { return 1; }\n    public static function fresh(): static { return new static(); }\n}\nclass Shed {\n    use Finds;\n    public function open(): int { return 2; }\n}\nfinal class Row {\n    public static function make(): self { return new self(); }\n    public static function late(): self { return new static(); }\n    public function wrapped(): object {\n        return new class { public function copy(): self { return new self(); } };\n    }\n    public function other(): Cell { return new Cell(); }\n    public function sell(int $a): Row { return $this; }\n    public function fail(): void { throw new InvalidArgumentException('a'); }\n    public function plain(): void { throw new \\InvalidArgumentException('a'); }\n}\nclass Cell {\n    public function sell(int $a): int { return 1; }\n    public function other(): int { return 1; }\n}\n",
            ),
            (
                "src/Page.php",
                "<?php\nnamespace Shop;\nclass Page {\n    public function found(): void {\n        $store = Store::find(1);\n        $store->open();\n    }\n    public function chained(): void {\n        (new Row())->other()->sell(1);\n    }\n    public function fluent(Row $theRowWithALongName): void {\n        $theRowWithALongName\n            ->sell(1)\n            ->sell(2)\n            ->sell(3)\n            ->sell(4)\n            ->sell(5)\n            ->sell(6)\n            ->sell(7)\n            ->sell(8)\n            ->other();\n    }\n    public function asked(Row $row): void {\n        $row = $row->other() ? $row\n            ->sell(1) : null;\n    }\n}\n",
            ),
        ],
    )?;
    let bad = "InvalidArgumentException src/BadValue.php:3";
    for (caller, expected, absent) in [
        ("Row.make", "Row src/Rows.php:16", "?"),
        ("Row.late", "Row src/Rows.php:16", "?"),
        ("Store.fresh", "Store src/Rows.php:7?", "Shed"),
        ("Row.fail", bad, "?"),
        ("Page.found", "open src/Rows.php:9", "open src/Rows.php:14"),
        (
            "Page.chained",
            "sell src/Rows.php:28",
            "sell src/Rows.php:23",
        ),
        (
            "Page.fluent",
            "other src/Rows.php:22",
            "other src/Rows.php:29",
        ),
        ("Page.asked", "sell src/Rows.php:23", "sell src/Rows.php:28"),
    ] {
        assert_members(&root, caller, &[expected], &[absent])?;
    }
    // A class without a name is not the class around it, a rooted name is none of the project.
    assert_members(&root, "Row.wrapped", &[], &["Row src"])?;
    assert_members(&root, "Row.plain", &[], &[bad])?;
    assert_members(&root, "Finds.find", &[], &["Finds", "Store", "Shed"])?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Kotlin, Scala and Groovy: the types and the names of the arguments choose one overload.
#[test]
fn arguments_choose_the_overload_in_other_jvm_languages() -> TestResult {
    let root = support::exclusive_dir("receiver-jvm-overloads")?;
    write(
        &root,
        &[(
            "src/Spec.kt",
            "package shop\nimport kotlin.reflect.KClass\nopen class TypeName\nclass ClassName(val name: String) : TypeName()\nfun KClass<*>.asClassName(): ClassName = ClassName(\"a\")\nclass Spec {\n  fun returns(type: TypeName, doc: Int = 1): Spec = this\n  fun returns(type: KClass<*>): Spec = this\n  fun returns(type: KClass<*>, doc: String, vararg rest: Any): Spec = this\n  fun tag(key: String, rows: List<String>): Spec = this\n  fun tag(key: String, block: (Int) -> Unit): Spec = this\n  fun size(a: Int): Spec = this\n  fun size(b: Int, c: Int = 2): Spec = this\n}\n",
        )],
    )?;
    for (body, expected) in [
        (
            "spec.returns(ClassName(\"b\"))",
            &["returns src/Spec.kt:7"][..],
        ),
        ("spec.returns(String::class)", &["returns src/Spec.kt:8"]),
        (
            "spec.returns(String::class, \"doc\", 1)",
            &["returns src/Spec.kt:9"],
        ),
        (
            "spec.returns(String::class.asClassName())",
            &["returns src/Spec.kt:7"],
        ),
        (
            "val name = ClassName(\"c\")\n  spec.returns(name)",
            &["returns src/Spec.kt:7"],
        ),
        ("spec.tag(\"a\") { it }", &["tag src/Spec.kt:11"]),
        ("spec.tag(\"a\", listOf(\"b\"))", &["tag src/Spec.kt:10"]),
        ("spec.size(b = 1)", &["size src/Spec.kt:13"]),
        // Both take an `Int`, so Kotlin prefers the one that needs no default value.
        ("spec.size(unknown())", &["size src/Spec.kt:12"]),
        (
            "spec.tag(\"a\", unknown())",
            &["tag src/Spec.kt:10?", "tag src/Spec.kt:11?"],
        ),
    ] {
        let source = format!("package shop\nfun run(spec: Spec) {{\n  {body}\n}}\n");
        write(&root, &[("src/Use.kt", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .filter(|target| target.starts_with(['r', 't', 's']))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    write(
        &root,
        &[
            (
                "other/Row.scala",
                "package depot\nclass Row {\n  def sell(a: Int): Row = this\n  def sell(a: String, b: String*): Row = this\n}\nobject Use {\n  def runs(row: Row): Row = row.sell(\"a\", \"b\")\n  def walks(row: Row): Row = row.sell(1)\n}\n",
            ),
            (
                "groovy/Cell.groovy",
                "package cells\nclass Cell {\n  Cell put(String a) { this }\n  Cell put(List a) { this }\n  Cell keeps() { this.put('ab') }\n}\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("runs", "sell other/Row.scala:4"),
        ("walks", "sell other/Row.scala:3"),
        ("keeps", "put groovy/Cell.groovy:3"),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with(['s', 'p']));
        assert_eq!(found, [expected], "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: a function as a value is a declaration, a local has the function it was given last, and a
/// method belongs to the object that a call made.
#[test]
fn lua_function_values_reach_their_calls() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-values")?;
    write(
        &root,
        &[
            (
                "shop.lua",
                "local M = {}\nM.open = function(a)\n  return a\nend\nlocal Row = {}\nfunction Row:sell(a) end\nfunction M.new() return setmetatable({}, Row) end\nfunction Row:next() return self end\nreturn M\n",
            ),
            (
                "tools.lua",
                "return {\n  cut = function(a) end,\n  paste = function(a) end,\n}\n",
            ),
            (
                "other.lua",
                "local M = {}\nM.open = function(a) end\nfunction M:sell(a) end\ncut = 1\nreturn M\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("shop.open(1)", &["open shop.lua:2"][..]),
        ("tools.cut(1)", &["cut tools.lua:2"]),
        ("paste(1)", &[]),
        (
            "local row = shop.new()\n  row:sell(1)",
            &["new shop.lua:7", "sell shop.lua:6"],
        ),
        (
            "shop.new():next():sell(1)",
            &["new shop.lua:7", "next shop.lua:8", "sell shop.lua:6"],
        ),
        (
            "local f = function() end\n  use(f)\n  f = function(a) end\n  f()",
            &["f use.lua:4", "f use.lua:6"],
        ),
        ("local t = { go = function() end }\n  t.go()", &[]),
    ] {
        let source = format!(
            "local shop = require 'shop'\nlocal tools = require 'tools'\nfunction run(use)\n  {body}\nend\n"
        );
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.contains(".lua:1"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: `T[name] = function(self) .. end` declares a method for every name that the file states,
/// in a loop over a list or through a function that gets the list, and none for a computed text.
#[test]
fn lua_methods_with_listed_names_are_declared() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-listed-names")?;
    write(
        &root,
        &[(
            "shop.lua",
            "local function class(properties)\n  local made = {}\n  for _, property in ipairs(properties) do\n    local name, check = property[1], property[2]\n    made[name] = function(self, value) return check(value) and self end\n  end\n  return made\nend\nlocal function checked(name, kind)\n  return {name, function(value) return type(value) == kind end}\nend\nlocal size = {\"size\", function() return true end}\nlocal Row = class({count = 2, checked(\"title\", \"string\"), size})\nlocal M = {}\nfor _, key in ipairs{\"year\", \"month\"} do\n  M[key] = function(self) return self end\nend\nfor _, key in ipairs(arg) do\n  M[key .. \"s\"] = function(self) return self end\nend\nfunction M.new() return setmetatable({}, Row) end\nreturn M\n",
        )],
    )?;
    for (body, expected) in [
        (
            "shop.new():title(1):size(2)",
            &["new shop.lua:21", "size shop.lua:5", "title shop.lua:5"][..],
        ),
        ("shop.year(1)", &["year shop.lua:16"]),
        // The second text of a property, a key of the list and a joined text are no methods.
        ("shop.new():string()", &["new shop.lua:21"]),
        ("shop.new():count()", &["new shop.lua:21"]),
        ("shop.new():years()", &["new shop.lua:21"]),
        // A method is no global function.
        ("title(1)", &[]),
    ] {
        let source = format!("local shop = require 'shop'\nfunction run()\n  {body}\nend\n");
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.ends_with(".lua:1"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: a method call on an unknown value reaches the only method of that name; a plain function,
/// a standard method, an object of another library and an ambiguous name are left alone.
#[test]
fn lua_unknown_receivers_reach_the_only_method() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-only-method")?;
    write(
        &root,
        &[
            (
                "shop.lua",
                "local M = {}\nlocal Row = {}\nfunction Row:sell(a) end\nfunction Row:keep() end\nfunction Row:find(a) end\nfunction Row:count() end\nfunction M.count(rows) end\nfunction M.total(rows) end\nfunction M.new() return setmetatable({}, Row) end\nfunction Row:next() return self end\nreturn M\n",
            ),
            (
                "box.lua",
                "local Box = {}\nfunction Box:keep() end\nreturn Box\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("first:sell(1)", &["sell shop.lua:3"][..]),
        ("first.rows[1]:sell(1)", &["sell shop.lua:3"]),
        ("first:open('a'):sell(1)", &["sell shop.lua:3"]),
        ("first:keep()", &[]),
        ("first:find('a')", &[]),
        ("first:total()", &[]),
        ("first.sell(1)", &[]),
        ("local row = lib.new()\n  row:sell(1)", &[]),
        ("local row = lib.new()\n  row:open('a'):sell(1)", &[]),
        (
            "local row = shop.new()\n  row:next('a'):keep()",
            &["keep shop.lua:4", "new shop.lua:9", "next shop.lua:10"],
        ),
        (
            "shop.new():count()",
            &["count shop.lua:6", "new shop.lua:9"],
        ),
    ] {
        let source = format!(
            "local shop = require 'shop'\nlocal lib = require 'lib'\nfunction run(first)\n  {body}\nend\n"
        );
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.ends_with(".lua:1"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: an object of a table of the file has the methods of that table, also `write` and `read`;
/// what another function gives back can be a file.
#[test]
fn lua_objects_have_the_methods_of_their_table() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-own-objects")?;
    for (body, expected) in [
        (
            "local w = new_writer()\n  w:write('a')",
            &["new_writer use.lua:7", "write use.lua:3"][..],
        ),
        (
            "new_writer():write('a')",
            &["new_writer use.lua:7", "write use.lua:3"],
        ),
        (
            "local w = M.new()\n  w:write('a')",
            &["new use.lua:8", "write use.lua:3"],
        ),
        (
            "local w = M.made()\n  w:write('a')",
            &["made use.lua:9", "write use.lua:3"],
        ),
        (
            "local w = maybe(1)\n  w:write('a')",
            &["maybe use.lua:14", "write use.lua:3"],
        ),
        (
            "local w = setmetatable({}, Writer)\n  w:write('a')",
            &["write use.lua:3"],
        ),
        (
            "local w = setmetatable({}, { __index = Writer })\n  w:write('a')",
            &["write use.lua:3"],
        ),
        // Methods that the table itself does not declare are looked for in the file.
        (
            "local w = new_writer()\n  w:push('a')",
            &["new_writer use.lua:7", "push use.lua:6"],
        ),
        (
            "local w = new_writer()\n  w:close()",
            &["new_writer use.lua:7"],
        ),
        (
            "local w = open_file('a')\n  w:write('a')",
            &["open_file use.lua:18"],
        ),
        (
            "local w = either(1)\n  w:write('a')",
            &["either use.lua:19"],
        ),
    ] {
        let source = format!(
            "local Writer = {{}}\nlocal Store = {{}}\nfunction Writer:write(s) end\nfunction Store:write(s) end\nfunction Store:close() end\nfunction Store:push(s) end\nlocal function new_writer() return setmetatable({{}}, Writer) end\nfunction M.new() return setmetatable({{}}, Writer) end\nM.made = function()\n  local self = setmetatable({{}}, Writer)\n  self.rows = 1\n  return self\nend\nlocal function maybe(a)\n  if not a then return nil, 'none' end\n  return new_writer()\nend\nlocal function open_file(name) return io.open(name) end\nlocal function either(a)\n  if a then return io.open(a) end\n  return new_writer()\nend\nfunction run()\n  {body}\nend\n"
        );
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: a name that gets another value without `local` names no computed method, and the colons of
/// a label are no method call.
#[test]
fn lua_changed_names_and_labels_say_nothing() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-changed-names")?;
    write(
        &root,
        &[(
            "shop.lua",
            "local M = {}\nfunction M:start(a) end\nlocal key = 'open_first'\nkey = 'open_second'\nM[key] = function(self) end\nlocal list = {'one', 'two'}\nlist[1] = 'three'\nfor _, name in ipairs(list) do M[name] = function(self) end end\nlocal kept = {'four'}\nkept[#kept + 1] = 'five'\nlocal rows = {key = 1, kept = 2, list = 3}\nfor _, name in ipairs(kept) do M[name] = function(self) end end\nreturn M\n",
        )],
    )?;
    for (body, expected) in [
        ("shop.four(1)", &["four shop.lua:12"][..]),
        ("shop.open_first(1)", &[]),
        ("shop.open_second(1)", &[]),
        ("shop.one(1)", &[]),
        ("start:start(1)", &["start shop.lua:2"]),
        ("::again:: start(1)", &[]),
    ] {
        let source = format!("local shop = require 'shop'\nfunction run(start)\n  {body}\nend\n");
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.ends_with(".lua:1"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: a table that a call makes has the functions of the tables that the call got and those that
/// the maker writes into it; an object that a method gave back and an unrelated table have none.
#[test]
fn lua_made_tables_have_the_functions_behind_them() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-made-tables")?;
    write(
        &root,
        &[
            (
                "class.lua",
                "local function is_a(self, kind) return true end\nlocal function call_ctor(obj)\n  rawset(obj, 'super', function(obj, ...) end)\nend\nlocal function _class(base, extra, c)\n  c = c or {}\n  c.is_a = is_a\n  c.catch = function(self, handler) end\n  return c\nend\nreturn setmetatable({}, {__call = function(_, ...) return _class(...) end})\n",
            ),
            (
                "shop.lua",
                "local class = require 'class'\nlocal Shop = {}\nlocal Row = {}\nfunction Row:open(a) end\nfunction Row:write(a) end\nlocal Other = {}\nfunction Other:open(a) end\nfunction Other:parse(a) end\nclass(nil, nil, Row)\nlocal Cell = class(Row)\nfunction Cell:close_up(a) self:super() end\nfunction Shop.cell() return Cell() end\nShop.Late = class{ _base = Row, late = function(self) end }\nsetmetatable(Shop, {__call = function(_, ...) return Cell(...):open(1)(...) end})\nreturn Shop\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("local s = shop()\n  s:open(1)", &["open shop.lua:4"][..]),
        ("shop():is_a(1)", &["is_a class.lua:1"]),
        ("shop():parse(1)", &["parse shop.lua:8"]),
        (
            "shop.cell():open(1)",
            &["cell shop.lua:12", "open shop.lua:4"],
        ),
        ("shop.Late(1):late()", &["late shop.lua:13"]),
        ("shop.Late(1):open(1)", &["open shop.lua:4"]),
        ("shop.Late:catch(1)", &["catch class.lua:8"]),
        // What a method gives back can be a text.
        (
            "local s = shop():open(1)\n  s:write(1)",
            &["open shop.lua:4"],
        ),
        ("shop():missing(1)", &[]),
    ] {
        let source = format!("local shop = require 'shop'\nfunction run()\n  {body}\nend\n");
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.ends_with(".lua:1") || target.starts_with("is_a"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    let shown = targets(&root, "close_up")?;
    assert!(
        shown.iter().any(|target| target == "super class.lua:3?"),
        "{shown:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: the methods that a function calls on its parameter tell the table; a method that several
/// tables of another file have stays open.
#[test]
fn lua_parameters_have_every_method_that_is_called() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-parameters")?;
    write(
        &root,
        &[(
            "shop.lua",
            "local Row, Cell, Box = {}, {}, {}\nfunction Row:open(a) end\nfunction Cell:open(a) end\nfunction Box:open(a) end\nfunction Row:sell(a) end\nfunction Cell:keep(a) end\nfunction Box:keep(a) end\nfunction here(row)\n  row:keep(1)\n  row:open(1)\nend\nreturn Row\n",
        )],
    )?;
    for (body, expected) in [
        (
            "row:open(1)\n  row:sell(1)",
            &["open shop.lua:2?", "sell shop.lua:5?"][..],
        ),
        ("row:open(1)", &[]),
        ("row:open(1)\n  row:keep(1)", &[]),
        ("row:sell(1)\n  other:open(1)", &["sell shop.lua:5?"]),
        ("row:sell(1)\n  row.open(1)", &["sell shop.lua:5?"]),
    ] {
        let source = format!("function run(row, other)\n  {body}\nend\n");
        write(&root, &[("use.lua", &source)])?;
        let mut found = targets(&root, "run")?;
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    let mut found = targets(&root, "here")?;
    found.sort();
    assert_eq!(
        found,
        [
            "keep shop.lua:6?",
            "keep shop.lua:7?",
            "open shop.lua:3?",
            "open shop.lua:4?"
        ]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: an entry that a computed key reads is one of the functions of the table, also through a
/// field; an entry of a written key and of a table without functions say nothing.
#[test]
fn lua_entries_are_the_functions_of_their_table() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-entries")?;
    for (body, expected) in [
        (
            "local f = actions[name]\n  f(1)",
            &["count use.lua:3?", "store use.lua:2?"][..],
        ),
        (
            "local f = extra[name] or actions[name]\n  f(1)",
            // `extra` holds a function, so it is a symbol that `run` reads.
            &[
                "count use.lua:3?",
                "extra use.lua:4",
                "more use.lua:4?",
                "store use.lua:2?",
            ],
        ),
        ("local f = actions['store']\n  f(1)", &[]),
        ("local f = rows[name]\n  f(1)", &[]),
        ("local f = name[name]\n  f(1)", &[]),
        ("local f = actions[name]\n  use(f)", &[]),
    ] {
        let source = format!(
            "local actions = {{}}\nfunction actions.store(a) end\nfunction actions.count(a) end\nlocal extra = {{ more = function(a) end }}\nlocal rows = {{}}\nlocal State = {{}}\nfunction State:pick(name)\n  local action = 'store'\n  if name then action = actions[name] end\n  return action, 1\nend\nfunction State:start(element) self.action, self.name = element:pick(1) end\nfunction State:close() self.action(1) end\nfunction run(name, use)\n  {body}\nend\n"
        );
        write(&root, &[("use.lua", &source)])?;
        let mut found = targets(&root, "run")?;
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    let mut found = targets(&root, "close")?;
    found.sort();
    assert_eq!(found, ["count use.lua:3?", "store use.lua:2?"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: `rows or require "rows"` and a module beside the file that asks for it.
#[test]
fn lua_modules_are_found_beside_their_users() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-near-modules")?;
    write(
        &root,
        &[
            (
                "tests/lua/rows.lua",
                "local M = {}\nfunction M.open(a) end\nreturn M\n",
            ),
            (
                "tests/use.lua",
                "local late\nlocal rows = require 'rows'\nlocal gone = require 'gone'\nfunction near() rows.open(1) end\nfunction later()\n  late = late or require 'rows'\n  late.open(1)\nend\nfunction never() gone.open(1) end\n",
            ),
            (
                "src/far.lua",
                "local rows = require 'rows'\nfunction far() rows.open(1) end\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("near", &["open tests/lua/rows.lua:2"][..]),
        ("later", &["open tests/lua/rows.lua:2?"]),
        ("never", &[]),
        ("far", &[]),
    ] {
        let mut found = targets(&root, caller)?;
        found.retain(|target| target.starts_with("open"));
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lua: every form in which a module reaches a name leads to its functions, also to a member that
/// is a function of another name; a conditional module is inferred.
#[test]
fn lua_module_values_reach_their_names() -> TestResult {
    let root = support::exclusive_dir("receiver-lua-module-values")?;
    write(
        &root,
        &[
            (
                "tools.lua",
                "local T = {}\nlocal Other = {}\nfunction T.cut(a) end\nfunction T.unpack(a) end\nfunction T.keys(a) end\nOther.gone = T.cut\nreturn T\n",
            ),
            (
                "rows.lua",
                "local tools = require 'tools'\nlocal Row = {}\nlocal cut = tools.cut\nRow.names = tools.keys\nRow.trim = cut\nRow.size = 5\nRow.late = cut\nlocal function swap(f) Row.late = f end\nfunction Row.new() return setmetatable({}, Row) end\nfunction Row:show() return self:names() end\nreturn Row\n",
            ),
        ],
    )?;
    for (head, body, expected) in [
        (
            "local ok, tools = pcall(require, 'tools')",
            "tools.cut(1)",
            &["cut tools.lua:3"][..],
        ),
        (
            "local ok, tools = pcall(require, 'tools')\nif not ok then tools = require 'other' end",
            "tools.cut(1)",
            &["cut tools.lua:3?"],
        ),
        (
            "tools = require 'tools'",
            "tools.cut(1)",
            &["cut tools.lua:3"],
        ),
        ("", "require 'tools'.cut(1)", &["cut tools.lua:3"]),
        ("", "require('tools') . cut(1)", &["cut tools.lua:3"]),
        (
            "local unpack = require('tools').unpack",
            "unpack({})",
            &["unpack tools.lua:4"],
        ),
        ("", "unpack({})", &[]),
        (
            "local ok, tools = pcall(load, 'tools')",
            "tools.cut(1)",
            &[],
        ),
        (
            "local rows = require 'rows'",
            "rows.trim(1)",
            &["cut tools.lua:3"],
        ),
        (
            "local rows = require 'rows'",
            "rows.new():names()",
            &["keys tools.lua:5?", "new rows.lua:9"],
        ),
        ("local rows = require 'rows'", "rows.size()", &[]),
        // Another function gets the name as well.
        ("local rows = require 'rows'", "rows.late(1)", &[]),
        ("local tools = require 'tools'", "tools.gone()", &[]),
    ] {
        let source = format!("{head}\nfunction run()\n  {body}\nend\n");
        write(&root, &[("use.lua", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .filter(|target| !target.trim_end_matches('?').ends_with(".lua:1"))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{head}: {body}");
    }
    let shown = targets(&root, "show")?;
    assert!(
        shown.iter().any(|target| target == "keys tools.lua:5"),
        "{shown:?}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Julia: a call runs the method that takes its arguments, from any file of the package, and
/// never the function of a name that is bound where the call stands.
#[test]
fn julia_calls_pick_the_method() -> TestResult {
    let root = support::exclusive_dir("receiver-julia-methods")?;
    write(
        &root,
        &[
            (
                "src/Shop.jl",
                "module Shop\ninclude(\"rows.jl\")\ninclude(\"side.jl\")\nusing .Side\ninclude(\"use.jl\")\nend\n",
            ),
            (
                "src/rows.jl",
                "abstract type AbstractRow{T} end\nstruct Row{T} <: AbstractRow{T}\n    n::T\nend\nstruct Bin{T}\n    n::T\n    Bin{T}(n) where T = new{T}(n)\nend\nBin(n::Int) = Bin{Int}(n)\nconst Line = Row\nadd!(r::AbstractRow{T}, n::Int) where {T} = n\nadd!(r::Row, n::String) = n\nadd!(r::Row, n, m) = n\nload(r) = r\nfunction twice(r::Row{T}) where {T} where {U}\n    r\nend\nBase.:(==)(a::Row, b::Row) = add!(a, 1)\n",
            ),
            (
                "src/side.jl",
                "module Side\nload(r) = r\nother(r) = load(r)\nend\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("add!(r, 1)", &["add! src/rows.jl:11"][..]),
        ("add!(r, \"a\")", &["add! src/rows.jl:12"]),
        ("add!(r, 1, 2)", &["add! src/rows.jl:13"]),
        ("Row(1)", &["Row src/rows.jl:2"]),
        ("Line(1)", &["Row src/rows.jl:2"]),
        ("Bin(1)", &["Bin src/rows.jl:9"]),
        ("Bin{Int}(1)", &["Bin src/rows.jl:7"]),
        ("twice(r)", &["twice src/rows.jl:15"]),
        ("load(r)", &["load src/rows.jl:14"]),
        ("Side.load(r)", &["load src/side.jl:2"]),
        ("load = x -> x\n    load(r)", &[]),
        ("for load in r\n        load(1)\n    end", &[]),
    ] {
        let source = format!("function run(r::Row)\n    {body}\nend\n");
        write(&root, &[("src/use.jl", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| target != "Row src/rows.jl:2" || expected.contains(&target.as_str()))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Julia: only what the text decides leaves a method out, a name with parameters stands for its
/// type, and with too many constructors the type is used, not called.
#[test]
fn julia_arguments_decide_only_what_they_prove() -> TestResult {
    let root = support::exclusive_dir("receiver-julia-arguments")?;
    write(
        &root,
        &[
            (
                "src/Shop.jl",
                "module Shop\nusing Base: Ordering, Forward\ninclude(\"rows.jl\")\ninclude(\"use.jl\")\nend\n",
            ),
            (
                "src/rows.jl",
                "small(n::Int64) = 1\nsmall(n) = 2\nstruct Own <: AbstractDict{Int,Int} end\nown(d::Own) = 1\nown(d) = 2\narr(v::AbstractArray{Pair}) = 1\narr(v) = 2\npick(p::Pair) = 1\npick(t::Tuple) = 2\nsorted(o::Ordering, x) = 1\nsorted(x::Pair, y) = 2\nstruct Heap{T,O}\n    x::T\n    Heap{T}(o::Int) where T = new{T,Int}(o)\nend\nHeap{T,O}() where {T,O} = Heap{T}(1)\nconst MinHeap{T} = Heap{T,Int}\nMinHeap(xs::Vector) = MinHeap{Int}()\nstruct Bag\n    x::Vector\n    Bag(a::Int, b, c) = new([])\nend\nBag(x::Int) = Bag(x, 1, 2)\nBag(x::String) = Bag(1, 1, 2)\nBag(x::Pair...) = Bag(1, 1, 2)\nBag(x::AbstractDict) = Bag(1, 1, 2)\nBag(x) = Bag(1, 1, 2)\nflat(x::AbstractVector) = 1\nflat(x) = 2\nwhole(x::Integer) = 1\nwhole(x) = 2\npairs(p::Pair...) = 1\npairs(p) = 2\npairs(a, b) = 3\n",
            ),
        ],
    )?;
    for (head, body, expected) in [
        (
            "run(n::Integer)",
            "small(n)",
            &["small src/rows.jl:1?", "small src/rows.jl:2?"][..],
        ),
        ("run(n::Int64)", "small(n)", &["small src/rows.jl:1"]),
        // Types without a row in the table and abstract ones between two others.
        (
            "run(r::AbstractUnitRange)",
            "flat(r)",
            &["flat src/rows.jl:28"],
        ),
        ("run(n::Signed)", "whole(n)", &["whole src/rows.jl:30"]),
        (
            "run(a::StridedArray)",
            "flat(a)",
            &["flat src/rows.jl:28?", "flat src/rows.jl:29?"],
        ),
        ("run(n::String)", "small(n)", &["small src/rows.jl:2"]),
        (
            "run(d::AbstractDict)",
            "own(d)",
            &["own src/rows.jl:4?", "own src/rows.jl:5?"],
        ),
        (
            "run()",
            "arr([1, 2])",
            &["arr src/rows.jl:6?", "arr src/rows.jl:7?"],
        ),
        ("run(ps::Pair...)", "pick(ps)", &["pick src/rows.jl:9"]),
        ("run(x)", "pick((x, 1))", &["pick src/rows.jl:9"]),
        ("run(x)", "pick((\"a\" => 1))", &["pick src/rows.jl:8"]),
        (
            "run(o::Ord, x) where {Ord<:Ordering}",
            "sorted(o, x)",
            &["sorted src/rows.jl:10"],
        ),
        ("run(x)", "sorted(Forward, x)", &["sorted src/rows.jl:10"]),
        ("run()", "MinHeap{Int}()", &["Heap src/rows.jl:16"]),
        ("run(xs)", "MinHeap(xs)", &["MinHeap src/rows.jl:18"]),
        // A generator is one argument and neither a pair nor what it goes over.
        (
            "run(d)",
            "pairs(k => v for (k, v) in d)",
            &["pairs src/rows.jl:33"],
        ),
        (
            "run(n::Int64)",
            "small(n for n in 1:2 if n > 1)",
            &["small src/rows.jl:2"],
        ),
    ] {
        let source = format!("function {head}\n    {body}\nend\n");
        write(&root, &[("src/use.jl", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            // The uses of the types beside the calls.
            .filter(|target| {
                !matches!(
                    target.as_str(),
                    "Own src/rows.jl:3" | "MinHeap src/rows.jl:17"
                )
            })
            .collect();
        found.sort();
        assert_eq!(found, expected, "{head}: {body}");
    }
    write(&root, &[("src/use.jl", "run(x) = Bag(x)\n")])?;
    let output = support::command(BINARY, &root)
        .args(["show", "run", "-C"])
        .arg(&root)
        .output()?;
    let card = String::from_utf8(output.stdout)?;
    let bag = card
        .lines()
        .find(|line| line.starts_with("> ") && line.contains("Bag"));
    assert!(
        bag.is_some_and(|line| line.contains("rows.jl:19") && line.ends_with("uses")),
        "{card}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Julia: a name holds what every assignment of its function makes, a block keeps the arguments
/// behind it, a name with parameters sets them, and a deprecated name counts for its own type only.
#[test]
fn julia_names_hold_what_the_text_makes() -> TestResult {
    let root = support::exclusive_dir("receiver-julia-names")?;
    write(
        &root,
        &[
            (
                "src/Shop.jl",
                "module Shop\ninclude(\"rows.jl\")\ninclude(\"use.jl\")\nend\n",
            ),
            (
                "src/rows.jl",
                "struct Row\n    x::Int\nend\nstruct Bin\n    x::Int\nend\nconst Both = Union{Row, Bin}\ntake(b::Both) = 1\ntake(n::Int) = 2\nsize_of(r::Row) = 1\nsize_of(b::Bin) = 2\nput(f::Function, x, y) = 1\nput(x::Vector, f, n) = 2\nput(x, s::String, n) = 3\nstruct Heap{T,O}\n    x::T\n    Heap{T}(o::Int) where T = new{T,Int}(o)\nend\nHeap{T,O}() where {T,O} = Heap{T}(1)\nHeap{T,Down}() where {T} = Heap{T}(2)\nconst Down = Base.ReverseOrdering{Base.ForwardOrdering}\nconst UpHeap{T} = Heap{T,Base.ForwardOrdering}\nconst DownHeap{T} = Heap{T,Down}\n@deprecate load(r::Row, n) size_of(r)\nkind(r::Row) = 1\nkind(r::Type{Row}) = 2\n",
            ),
            (
                "test/rows.jl",
                "@testset \"a\" begin\n    r = Row(1)\n    size_of(r)\nend\n@testset \"b\" begin\n    r = Bin(1)\n    size_of(r)\nend\n",
            ),
        ],
    )?;
    let calls = |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let mut found: Vec<String> = targets(&root, name)?
            .into_iter()
            // The types that a body makes beside the call.
            .filter(|target| {
                !["Row ", "Bin ", "UpHeap ", "DownHeap "]
                    .iter()
                    .any(|made| target.starts_with(made))
            })
            .collect();
        found.sort();
        Ok(found)
    };
    let either = &["size_of src/rows.jl:10?", "size_of src/rows.jl:11?"][..];
    for (head, body, expected) in [
        (
            "run()",
            "r = Row(1)\n    size_of(r)",
            &["size_of src/rows.jl:10"][..],
        ),
        (
            "run()",
            "r = Row(1)\n    r = other()\n    size_of(r)",
            either,
        ),
        ("run(r::Row)", "size_of(r)", &["size_of src/rows.jl:10"]),
        ("run(r::Row)", "r = other()\n    size_of(r)", either),
        (
            "run(rows)",
            "map(function (r) size_of(r) end, rows)",
            either,
        ),
        ("run(r::Row)", "take(r)", &["take src/rows.jl:8"]),
        ("run(n::Int)", "take(n)", &["take src/rows.jl:9"]),
        (
            "run(rows::Vector)",
            "put(rows, x -> begin\n        for r in rows\n            other(r)\n        end\n    end, 1)",
            &["put src/rows.jl:13"],
        ),
        (
            "run(rows::Vector)",
            "put(rows, 2) do x\n        x\n    end",
            &["put src/rows.jl:12"],
        ),
        ("run()", "UpHeap{Int}()", &["Heap src/rows.jl:19"]),
        ("run()", "DownHeap{Int}()", &["Heap src/rows.jl:20"]),
        ("run(r::Row)", "load(r, 1)", &["load src/rows.jl:24"]),
        ("run(d)", "load(d, 1)", &[]),
        ("run(rows)", "map(load, rows)", &[]),
        ("run(r::Row)", "kind(typeof(r))", &["kind src/rows.jl:26"]),
    ] {
        let source = format!("function {head}\n    {body}\nend\n");
        write(&root, &[("src/use.jl", &source)])?;
        assert_eq!(calls("run")?, expected, "{head}: {body}");
    }
    assert_eq!(
        calls("test/rows.jl")?,
        ["size_of src/rows.jl:10", "size_of src/rows.jl:11"]
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// R: methods of R6 classes, generic functions with their methods, aliases and replacement calls.
#[test]
fn r_classes_and_generics_reach_their_methods() -> TestResult {
    let root = support::exclusive_dir("receiver-r-classes")?;
    write(
        &root,
        &[
            ("DESCRIPTION", "Package: shop\nVersion: 1.0\n"),
            (
                "R/base.R",
                "Base <- R6Class(\"Base\", public = list(\n  pay = function() 1,\n  log = function() 1\n))\nAccount <- R6::R6Class(\"Account\", inherit = Base,\n  public = list(\n    pay = function(n) {\n      private$check(n)\n      super$pay()\n    }\n  ),\n  private = list(check = function(n) n)\n)\ntotal <- function(x, ...) UseMethod(\"total\")\ntotal.default <- function(x, ...) 1\ntotal.account <- function(x, ...) 2\nsetGeneric(\"size\", function(x) standardGeneric(\"size\"))\nsetMethod(\"size\", \"Box\", function(x) x@n)\nsetMethod(\"rep\", \"Box\", function(x, ...) x)\nsum_all <- total\n`day<-` <- function(x, value) x\nday <- function(x) x\n`%or%` <- function(a, b) a\nload <- memoise(function(path) path)\nsetClass(\"Box\", representation(n = \"numeric\"))\n",
            ),
        ],
    )?;
    for (body, expected) in [
        (
            "a <- Account$new()\n  a$pay(1)",
            &["Account R/base.R:5", "pay R/base.R:7"][..],
        ),
        (
            "a <- Account$new()\n  a$log()",
            &["Account R/base.R:5", "log R/base.R:3"],
        ),
        ("total(x)", &["total R/base.R:14"]),
        ("sum_all(x)", &["total R/base.R:14"]),
        ("size(x)", &["size R/base.R:17"]),
        ("rep(x)", &[]),
        ("day(x) <- 5", &["day<- R/base.R:21"]),
        ("day(x)", &["day R/base.R:22"]),
        ("x %or% y", &["%or% R/base.R:23"]),
        ("load(x)", &["load R/base.R:24"]),
        ("new(\"Box\", n = 1)", &["Box R/base.R:25"]),
        ("pay(x)", &[]),
        ("other$pay(x)", &[]),
    ] {
        let source = format!("run <- function(x, y) {{\n  {body}\n}}\n");
        write(&root, &[("R/use.R", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    let mut inside = targets(&root, "Account.pay")?;
    inside.sort();
    assert_eq!(inside, ["check R/base.R:12", "pay R/base.R:2"]);
    // The helper shows the last part of `total.account`.
    let mut methods = targets(&root, "R.total")?;
    methods.sort();
    assert_eq!(methods, ["account R/base.R:16?", "default R/base.R:15?"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Fortran: bindings of a type and its parent, generic names by type, kind and rank, renames and
/// names that only another module sees.
#[test]
fn fortran_calls_pick_the_specific_procedure() -> TestResult {
    let root = support::exclusive_dir("receiver-fortran")?;
    write(
        &root,
        &[
            (
                "src/lists.f90",
                "module lists\n  implicit none\n  integer, parameter :: wp = 8\n  type :: base\n    integer :: n\n  contains\n    procedure :: clear => base_clear\n  end type\n  type, extends(base) :: list\n    type(base) :: head\n    real(wp) :: rows(3)\n  contains\n    procedure :: add_one, add_all\n    generic :: add => add_one, add_all\n  end type\n  interface to_text\n    module procedure int_text, real_text\n  end interface\ncontains\n  subroutine base_clear(this)\n    class(base) :: this\n  end subroutine\n  subroutine add_one(this, x)\n    class(list) :: this\n    real(wp), intent(in) :: x\n  end subroutine\n  subroutine add_all(this, x, last)\n    class(list) :: this\n    real(wp), intent(in) :: x(:)\n    logical, optional :: last\n  end subroutine\n  function int_text(i) result(s)\n    integer, intent(in) :: i\n    character(len=9) :: s\n  end function\n  function real_text(r) result(s)\n    real(wp), intent(in) :: r\n    character(len=9) :: s\n  end function\n  subroutine hidden()\n  end subroutine\nend module\n",
            ),
            (
                "src/other.f90",
                "module other\n  interface\n    module subroutine start(n)\n      integer :: n\n    end subroutine\n  end interface\ncontains\n  subroutine hidden()\n  end subroutine\nend module\n",
            ),
            (
                "src/other_start.f90",
                "submodule (other) starting\ncontains\n  module subroutine start(n)\n    integer :: n\n  end subroutine\nend submodule\n",
            ),
            (
                "src/alone.f90",
                "subroutine alone()\nend subroutine\nsubroutine twice()\nend subroutine\nsubroutine given()\nend subroutine\nsubroutine closes()\nend subroutine\n",
            ),
            ("src/twice.f90", "subroutine twice()\nend subroutine\n"),
        ],
    )?;
    for (body, expected) in [
        ("call l%add(1.0_wp)", &["add_one src/lists.f90:23"][..]),
        (
            "call l%add([1.0_wp, 2.0_wp])",
            &["add_all src/lists.f90:27"],
        ),
        ("call l%add(x, last=.true.)", &["add_all src/lists.f90:27"]),
        ("call l%add(l%rows(2))", &["add_one src/lists.f90:23"]),
        ("call l%add(l%rows(1:2))", &["add_all src/lists.f90:27"]),
        ("CALL L%CLEAR()", &["base_clear src/lists.f90:20"]),
        ("call l%head%clear()", &["base_clear src/lists.f90:20"]),
        ("s = to_text(3)", &["int_text src/lists.f90:32"]),
        ("s = to_text(x(1))", &["real_text src/lists.f90:36"]),
        ("s = text(3)", &["int_text src/lists.f90:32"]),
        ("call hidden()", &["hidden src/other.f90:8"]),
        ("call start(1)", &["start src/other_start.f90:3"]),
        // An argument, a function of C and an abstract interface are no procedure of the tree.
        ("call given()", &["given src/use.f90:12"]),
        ("call closes()", &["closes src/use.f90:14"]),
        // One procedure outside of modules is the one of the interface, of two nobody knows.
        ("call alone()", &["alone src/alone.f90:1"]),
        ("call twice()", &["twice src/use.f90:10"]),
        ("s = int_text(3)", &[]),
        ("y = x(3)", &[]),
    ] {
        let source = format!(
            "subroutine run(l, x, given)\n  use lists, only: list, wp, to_text, text => to_text\n  use other\n  type(list) :: l\n  real(wp) :: x(:), y\n  character(len=9) :: s\n  interface\n    subroutine alone()\n    end subroutine\n    subroutine twice()\n    end subroutine\n    subroutine given()\n    end subroutine\n    subroutine closes() bind(c)\n    end subroutine\n  end interface\n  {body}\nend subroutine\n"
        );
        write(&root, &[("src/use.f90", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.starts_with("list ") && !target.starts_with("wp "))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Pascal: overloads by type, methods of the parent, helpers, nested types, functions without
/// parentheses, and names that a unit does not see.
#[test]
fn pascal_calls_pick_the_routine() -> TestResult {
    let root = support::exclusive_dir("receiver-pascal")?;
    write(
        &root,
        &[
            (
                "Rows.pas",
                "unit Rows;\ninterface\ntype\n  TColor = (Red, Green);\n  TBytes = array of Byte; TPlace = record X: Integer; end;\n  TBase = class\n    constructor Create(N: Integer);\n    procedure Clear; virtual;\n  end;\n  TRow = class(TBase)\n  strict private type\n    TCell = record\n      function Copy: TCell;\n    end;\n  private\n    FCell: TCell;\n    FName: string;\n  public\n    procedure Add(N: Integer); overload;\n    procedure Add(const S: string); overload;\n    procedure Add(C: TColor); overload;\n    procedure Add(const B: TBytes); overload;\n    procedure Put(const C: TPlace); overload; procedure Put(const B: TBytes); overload; procedure Clear; override;\n    function Next: TRow;\n    property Name: string read FName;\n  end;\n  TRows = array of TRow;\n  TNames = record helper for string\n    function Short: string;\n  end;\nprocedure Load(N: Integer);\nimplementation\nconstructor TBase.Create(N: Integer);\nbegin\nend;\nprocedure TBase.Clear;\nbegin\nend;\nfunction TRow.TCell.Copy: TCell;\nbegin\nend;\nprocedure TRow.Add(N: Integer);\nbegin\nend;\nprocedure TRow.Add(const S: string);\nbegin\nend;\nprocedure TRow.Add(C: TColor);\nbegin\nend;\nprocedure TRow.Add(const B: TBytes);\nbegin\nend;\nprocedure TRow.Clear;\nbegin\n  inherited Clear;\n  FCell.Copy;\nend;\nfunction TRow.Next: TRow;\nbegin\nend;\nfunction TNames.Short: string;\nbegin\nend;\nprocedure Load(N: Integer);\nbegin\nend;\nprocedure TRow.Put(const C: TPlace);\nbegin\nend;\nprocedure TRow.Put(const B: TBytes);\nbegin\nend;\nend.\n",
            ),
            (
                "Hidden.pas",
                "unit Hidden;\ninterface\nprocedure Secret;\nprocedure Load(N: Integer);\nimplementation\nprocedure Secret;\nbegin\nend;\nprocedure Load(N: Integer);\nbegin\nend;\nend.\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("R.Add(1);", &["Add Rows.pas:42"][..]),
        ("R.Add(Bits shr 3);", &["Add Rows.pas:42"]),
        ("R.Add(Other.Bits * 8);", &["Add Rows.pas:42"]),
        ("R.Put(nil);", &["Put Rows.pas:71"]),
        ("R.Add('text');", &["Add Rows.pas:45"]),
        ("R.Add(TColor.Red);", &["Add Rows.pas:48"]),
        ("R.Add(B);", &["Add Rows.pas:51"]),
        ("R.Add(R.Name);", &["Add Rows.pas:45"]),
        (
            "All[0].Next.Clear;",
            &["Clear Rows.pas:54", "Next Rows.pas:59"],
        ),
        ("if R.Next = nil then Exit;", &["Next Rows.pas:59"]),
        ("R := TRow.Create(1);", &["Create Rows.pas:33"]),
        ("S.Short;", &["Short Rows.pas:62"]),
        ("Load(1);", &["Load Rows.pas:65"]),
        ("Rows.Load(1);", &["Load Rows.pas:65"]),
        ("Load(R.Name.Length);", &["Load Rows.pas:65"]),
        ("S := R.Name;", &[]),
    ] {
        let source = format!(
            "unit Use;\ninterface\nuses Rows;\nimplementation\nprocedure Run(R: TRow; B: TBytes);\nvar\n  All: TRows;\n  S: string;\nbegin\n  {body}\nend;\nend.\n"
        );
        write(&root, &[("Use.pas", &source)])?;
        let mut found: Vec<String> = targets(&root, "Run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .filter(|target| !target.starts_with('T'))
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    let mut inside = targets(&root, "TRow.Clear")?;
    inside.sort();
    assert_eq!(inside, ["Clear Rows.pas:36", "Copy Rows.pas:39"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Pascal: a class constructor takes no body of a constructor, an interface gives a class no
/// methods, and a type inside of a type belongs to its unit.
#[test]
fn pascal_types_keep_their_own_routines() -> TestResult {
    let root = support::exclusive_dir("receiver-pascal-own")?;
    write(
        &root,
        &[
            (
                "Fact.pas",
                "unit Fact;\ninterface\ntype\n  TBytes = array of Byte;\n  TMime = class\n    class constructor Create;\n    constructor Create;\n  end;\n  IFeed = interface\n    procedure Feed(const A: TBytes); overload;\n    procedure Feed(const A: TBytes; N: Integer); overload;\n  end;\n  THash = class(TObject)\n    procedure Feed(const A: TBytes); overload;\n    procedure Feed(const A: TBytes; N: Integer); overload; virtual;\n  end;\n  TBlock = class(THash)\n  end;\n  TShake = class(TBlock, IFeed)\n    procedure Feed(const A: TBytes; N: Integer); override;\n  end;\n  TFactory = class\n  public type\n    TCRC = class\n      class function Make(N: Integer): Integer; static;\n    end;\n  end;\nimplementation\nconstructor TMime.Create;\nbegin\nend;\nclass constructor TMime.Create;\nbegin\nend;\nprocedure THash.Feed(const A: TBytes);\nbegin\nend;\nprocedure THash.Feed(const A: TBytes; N: Integer);\nbegin\nend;\nprocedure TShake.Feed(const A: TBytes; N: Integer);\nbegin\nend;\nclass function TFactory.TCRC.Make(N: Integer): Integer;\nbegin\nend;\nend.\n",
            ),
            (
                "Crc.pas",
                "unit Crc;\ninterface\ntype\n  TCRC = class\n    class function Make(N: Integer): Integer; static;\n  end;\nimplementation\nclass function TCRC.Make(N: Integer): Integer;\nbegin\nend;\nend.\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("TMime.Create;", "Create Fact.pas:29"),
        ("S.Feed(B);", "Feed Fact.pas:35"),
        ("S.Feed(B, 1);", "Feed Fact.pas:41"),
        ("TFactory.TCRC.Make(1);", "Make Fact.pas:44"),
        ("TCRC.Make(1);", "Make Crc.pas:8"),
    ] {
        let source = format!(
            "unit Main;\ninterface\nuses Fact, Crc;\nimplementation\nprocedure Run(S: TShake; B: TBytes);\nbegin\n  {body}\nend;\nend.\n"
        );
        write(&root, &[("Main.pas", &source)])?;
        let found: Vec<String> = targets(&root, "Run")?
            .into_iter()
            .filter(|target| !target.starts_with('T'))
            .collect();
        assert_eq!(found, [expected], "{body}");
    }
    // Two types with inner types of one name, a type declared once per condition.
    write(
        &root,
        &[
            (
                "Deep.pas",
                "unit Deep;\ninterface\nuses Crc, Fact;\ntype\n{$IFDEF FPC}\n  TSlice = record\n    function Size: Integer;\n  end;\n{$ELSE}\n  TSlice = record\n    function Size: Integer;\n  end;\n{$ENDIF}\n  TOne = class\n  type\n    TNode = class\n      procedure Run;\n    end;\n  public\n    procedure Go;\n  end;\n  TTwo = class\n  type\n    TNode = class\n      procedure Run;\n    end;\n  public\n    procedure Go;\n  end;\nimplementation\n{$IFDEF FPC}\nfunction TSlice.Size: Integer;\nbegin\nend;\n{$ELSE}\nfunction TSlice.Size: Integer;\nbegin\nend;\n{$ENDIF}\nprocedure TOne.TNode.Run;\nbegin\nend;\nprocedure TTwo.TNode.Run;\nbegin\nend;\nprocedure TOne.Go;\nbegin\n  TNode.Run();\nend;\nprocedure TTwo.Go;\nbegin\n  TNode.Run();\nend;\nend.\n",
            ),
            (
                "Abc.pas",
                "unit Abc;\ninterface\ntype\n  TCRC = class\n    class function Make(N: Integer): Integer; static;\n  end;\nimplementation\nclass function TCRC.Make(N: Integer): Integer;\nbegin\nend;\nend.\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("TOne.Go", "Run Deep.pas:40"),
        ("TTwo.Go", "Run Deep.pas:43"),
    ] {
        let found: Vec<String> = targets(&root, caller)?
            .into_iter()
            .filter(|target| !target.starts_with('T'))
            .collect();
        assert_eq!(found, [expected], "{caller}");
    }
    // The unit used last wins, whatever its name; an inner type of it hides nothing.
    for (uses, body, expected) in [
        ("Crc, Abc", "TCRC.Make(1);", "Make Abc.pas:8"),
        ("Abc, Crc", "TCRC.Make(1);", "Make Crc.pas:8"),
        ("Crc, Fact", "TCRC.Make(1);", "Make Crc.pas:8"),
        ("Crc, Fact", "TFactory.TCRC.Make(1);", "Make Fact.pas:44"),
        ("Deep, Fact", "V.Size();", "Size Deep.pas:32"),
    ] {
        let source = format!(
            "unit Main;\ninterface\nuses {uses};\nimplementation\nprocedure Run(V: TSlice);\nbegin\n  {body}\nend;\nend.\n"
        );
        write(&root, &[("Main.pas", &source)])?;
        let found: Vec<String> = targets(&root, "Main.pas:5")?
            .into_iter()
            .filter(|target| !target.starts_with('T'))
            .collect();
        assert_eq!(found, [expected], "{uses}: {body}");
    }
    // A type or alias inside of a class is known in the classes below it; the elements of a list
    // tell an array from a set.
    write(
        &root,
        &[
            (
                "Base.pas",
                "unit Base;\ninterface\ntype\n  TBase = class\n  protected type\n    TKey = Integer;\n    TStyle = (fsBold, fsItalic);\n    TStyles = set of TStyle;\n    TCell = class\n      procedure Copy;\n    end;\n  public\n    procedure Put(A: TKey); overload;\n    procedure Put(A: string); overload;\n    procedure Draw(Styles: TStyles); overload;\n    procedure Draw(Items: array of Integer); overload;\n  end;\nimplementation\nprocedure TBase.TCell.Copy;\nbegin\nend;\nprocedure TBase.Put(A: TKey);\nbegin\nend;\nprocedure TBase.Put(A: string);\nbegin\nend;\nprocedure TBase.Draw(Styles: TStyles);\nbegin\nend;\nprocedure TBase.Draw(Items: array of Integer);\nbegin\nend;\nend.\n",
            ),
            (
                "Child.pas",
                "unit Child;\ninterface\nuses Base;\ntype\n  TChild = class(TBase)\n    procedure Run(K: TKey);\n    procedure Move(C: TCell);\n    procedure Bold;\n    procedure Count;\n    procedure Style(S: TStyle);\n  end;\nimplementation\nprocedure TChild.Run(K: TKey);\nbegin\n  Put(K);\nend;\nprocedure TChild.Move(C: TCell);\nbegin\n  C.Copy();\nend;\nprocedure TChild.Bold;\nbegin\n  Draw([fsBold]);\nend;\nprocedure TChild.Count;\nbegin\n  Draw([1, 2]);\nend;\nprocedure TChild.Style(S: TStyle);\nbegin\n  Draw([S]);\nend;\nend.\n",
            ),
        ],
    )?;
    for (caller, expected) in [
        ("TChild.Run", &["Put Base.pas:22"][..]),
        ("TChild.Move", &["Copy Base.pas:19"]),
        ("TChild.Bold", &["Draw Base.pas:28?", "Draw Base.pas:31?"]),
        ("TChild.Count", &["Draw Base.pas:31"]),
        ("TChild.Style", &["Draw Base.pas:28"]),
    ] {
        let mut found: Vec<String> = targets(&root, caller)?
            .into_iter()
            .filter(|target| !target.starts_with('T'))
            .collect();
        found.sort();
        assert_eq!(found, expected, "{caller}");
    }
    // All elements of a list choose the overload, whatever its place in the class.
    write(
        &root,
        &[(
            "Sums.pas",
            "unit Sums;\ninterface\ntype\n  TSmall = set of Byte;\n  TCalc = class\n    procedure Sum(A: array of Double); overload;\n    procedure Sum(A: array of Integer); overload;\n    procedure Log(A: array of Int64); overload;\n    procedure Log(A: array of Integer); overload;\n    procedure Txt(A: array of Char); overload;\n    procedure Txt(A: array of string); overload;\n    procedure Both(A: TSmall); overload;\n    procedure Both(A: array of Integer); overload;\n    procedure Whole;\n    procedure Mixed;\n    procedure Long;\n    procedure Texts(const Name: string);\n    procedure Sets;\n    procedure Open(const Name: string);\n  end;\nimplementation\nprocedure TCalc.Sum(A: array of Double);\nbegin\nend;\nprocedure TCalc.Sum(A: array of Integer);\nbegin\nend;\nprocedure TCalc.Log(A: array of Int64);\nbegin\nend;\nprocedure TCalc.Log(A: array of Integer);\nbegin\nend;\nprocedure TCalc.Txt(A: array of Char);\nbegin\nend;\nprocedure TCalc.Txt(A: array of string);\nbegin\nend;\nprocedure TCalc.Both(A: TSmall);\nbegin\nend;\nprocedure TCalc.Both(A: array of Integer);\nbegin\nend;\nprocedure TCalc.Whole;\nbegin\n  Sum([1, -2]);\nend;\nprocedure TCalc.Mixed;\nbegin\n  Sum([1, 2.5]);\nend;\nprocedure TCalc.Long;\nbegin\n  Log([1, 2]);\nend;\nprocedure TCalc.Texts(const Name: string);\nbegin\n  Txt(['a', Name]);\nend;\nprocedure TCalc.Sets;\nbegin\n  Both([1, 2]);\nend;\nprocedure TCalc.Open(const Name: string);\nbegin\n  Sum([1, Load(Name)]);\nend;\nend.\n",
        )],
    )?;
    for (caller, expected) in [
        ("TCalc.Whole", &["Sum Sums.pas:25"][..]),
        ("TCalc.Mixed", &["Sum Sums.pas:22"]),
        ("TCalc.Long", &["Log Sums.pas:31"]),
        ("TCalc.Texts", &["Txt Sums.pas:37"]),
        ("TCalc.Sets", &["Both Sums.pas:40?", "Both Sums.pas:43?"]),
        ("TCalc.Open", &["Sum Sums.pas:22?", "Sum Sums.pas:25?"]),
    ] {
        let mut found: Vec<String> = targets(&root, caller)?
            .into_iter()
            .filter(|target| target.contains("Sums.pas"))
            .filter(|target| !target.starts_with("TSmall"))
            .collect();
        found.sort();
        assert_eq!(found, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// OCaml: the last binding in front of a use decides, `open` and `include` bind the names of a
/// module, and functors, aliases and `and` lead to the definition.
#[test]
fn ocaml_names_follow_the_scope() -> TestResult {
    let root = support::exclusive_dir("receiver-ocaml-scopes")?;
    write(
        &root,
        &[
            (
                "lib/rows.ml",
                "let load x = x\nlet size x = x\nlet rec even x = odd x\nand odd x = even x\nmodule Cell = struct\n  let copy x = x\nend\nmodule Make (X : Map.OrderedType) = struct\n  include Cell\n  let add x = x\nend\nlet ( >>= ) x f = f x\ntype 'a iter = 'a -> unit\n",
            ),
            (
                "lib/tools.ml",
                "include Rows\nlet load x = x\nmodule Short = Rows.Cell\n",
            ),
            ("lib/list.ml", "let mine x = x\n"),
            (
                "lib/choice.ml",
                "[@@@ifge 4.13]\nlet get x = x\n[@@@else_]\nlet get x = x\nlet near x = get x\n[@@@endif]\nlet far x = get x\n",
            ),
            (
                "lib/pick.ml",
                "[@@@ifge 5.0]\nmodule M = struct\n  let go x = x\nend\n[@@@else_]\nmodule M = struct\n  let go x = x\nend\nlet beside x = M.go x\n[@@@endif]\nlet picked x = M.go x\n",
            ),
            (
                "lib/opens.ml",
                "[%%if x]\nopen Rows\n[%%else]\nopen Tools\n[%%endif]\nlet opened x = load x\n",
            ),
            (
                "lib/partly.ml",
                "open Rows\n[%%if x]\nlet size x = x\n[%%endif]\nlet partly x = size x\n",
            ),
            ("lib/run.ml", "let run x = x\n"),
        ],
    )?;
    for (body, expected) in [
        ("Rows.load x", &["load lib/rows.ml:1"][..]),
        ("Tools.load x", &["load lib/tools.ml:2"]),
        ("Tools.size x", &["size lib/rows.ml:2"]),
        ("Tools.Short.copy x", &["copy lib/rows.ml:6"]),
        (
            "let open Tools in size (load x)",
            &["load lib/tools.ml:2", "size lib/rows.ml:2"],
        ),
        ("Rows.(odd x)", &["odd lib/rows.ml:4"]),
        ("own x", &["own lib/use.ml:1"]),
        ("let own y = y in own x", &[]),
        ("(fun own -> own x) x", &[]),
        ("match x with own -> own x", &[]),
        (
            "let module M = Rows.Make (Int) in M.add (M.copy x)",
            &["add lib/rows.ml:10", "copy lib/rows.ml:6"],
        ),
        (
            "Rows.(x >>= own)",
            &[">>= lib/rows.ml:12", "own lib/use.ml:1"],
        ),
        ("{ run = own }", &["own lib/use.ml:1"]),
        ("let open Rows in iter x", &[]),
        (
            "Choice.get x",
            &["get lib/choice.ml:2", "get lib/choice.ml:4"],
        ),
        ("Hashtbl.load x", &[]),
        ("size x", &[]),
    ] {
        let source = format!("let own x = x\nlet run x = {body}\nlet own x = x\n");
        write(&root, &[("lib/use.ml", &source)])?;
        let mut found: Vec<String> = targets(&root, "lib/use.run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    // The build has one of both, a use beside a definition that one.
    assert_eq!(
        targets(&root, "lib/choice.far")?,
        ["get lib/choice.ml:4?", "get lib/choice.ml:2?"]
    );
    for (caller, expected) in [
        ("lib/choice.near", &["get lib/choice.ml:4"][..]),
        ("lib/pick.beside", &["go lib/pick.ml:7"]),
        ("lib/pick.picked", &["go lib/pick.ml:7?"]),
        ("lib/opens.opened", &["load lib/tools.ml:2?"]),
        (
            "lib/partly.partly",
            &["size lib/rows.ml:2?", "size lib/partly.ml:3?"],
        ),
    ] {
        assert_eq!(targets(&root, caller)?, expected, "{caller}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Common Lisp: what stands behind a binding, a slot or `loop` is a call, names and data are not;
/// a generic function answers for its methods, a class for `make-instance`.
#[test]
fn lisp_lists_are_calls_by_their_place() -> TestResult {
    let root = support::exclusive_dir("receiver-lisp-forms")?;
    write(
        &root,
        &[(
            "rows.lisp",
            "(defpackage :rows (:use :cl))\n(in-package :rows)\n(defclass row ()\n  ((name :initarg :name :accessor row-name)\n   (size :initform (first-size))))\n(defun first-size () 1)\n(defun item (x) x)\n(defun wanted (x) x)\n(defgeneric draw (x))\n(defmethod draw ((x row)) (item x))\n(defmethod draw ((x string)) (wanted x))\n(defmacro with-row ((var value) &body body) `(let ((,var ,value)) ,@body))\n(defstruct point x y)\n(defun sums (xs)\n  (loop for x of-type fixnum in xs sum (item x)))\n",
        )],
    )?;
    for (body, expected) in [
        ("(item x)", &["item rows.lisp:7"][..]),
        ("(let ((item 1) (y (wanted x))) y)", &["wanted rows.lisp:8"]),
        ("(let* ((item (wanted x))) item)", &["wanted rows.lisp:8"]),
        ("(flet ((item (y) y)) (item x))", &[]),
        ("'(item x)", &[]),
        ("(mapcar #'item x)", &["item rows.lisp:7"]),
        ("(mapcar 'item x)", &["item rows.lisp:7"]),
        (
            "(loop for (item y) in (wanted x) collect (row-name y))",
            &["row-name rows.lisp:4", "wanted rows.lisp:8"],
        ),
        (
            "(with-row (item (wanted x)) item)",
            &["wanted rows.lisp:8", "with-row rows.lisp:12"],
        ),
        ("(case x (item (wanted x)))", &["wanted rows.lisp:8"]),
        ("(draw x)", &["draw rows.lisp:9"]),
        ("(make-instance 'row :name x)", &["row rows.lisp:3"]),
        ("(make-point :x x)", &["point rows.lisp:13"]),
        ("(point-x x)", &["point rows.lisp:13"]),
        ("(setf (row-name x) 1)", &["row-name rows.lisp:4"]),
    ] {
        let source = format!("(in-package :rows)\n(defun run (x &optional (item 1))\n  {body})\n");
        write(&root, &[("use.lisp", &source)])?;
        let mut found: Vec<String> = targets(&root, "run")?
            .into_iter()
            .map(|target| target.trim_end_matches('?').to_owned())
            .collect();
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    assert_eq!(targets(&root, "sums")?, ["item rows.lisp:7"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Solidity: overloads, `using X for Y`, `super` and the linear order of the bases decide what a
/// call runs; a call that no declaration explains has no target.
#[test]
fn solidity_calls_pick_the_function() -> TestResult {
    let root = support::exclusive_dir("receiver-solidity-calls")?;
    write(
        &root,
        &[
            (
                "Rows.sol",
                "pragma solidity ^0.8.0;\nstruct Row { uint256 id; address owner; }\ntype Amount is uint128;\nfunction half(uint256 x) pure returns (uint256) { return x / 2; }\nlibrary RowLib {\n  function add(Row storage self, uint256 x) internal returns (Row storage) { return self; }\n  function add(Row storage self, bytes32 x) internal {}\n  function twice(uint256 x) internal pure returns (uint256) { return x; }\n  error Failed(uint256 id);\n  event Done(uint256 id);\n}\ninterface Token {\n  function send(address to, uint256 x) external returns (bool);\n}\nlibrary Limits { uint256 constant MOST = 5; enum Mode { Slow, Fast } }\nenum Grade { Bad, Good }\nuint256 constant LEAST = 1;\n",
            ),
            (
                "Base.sol",
                "pragma solidity ^0.8.0;\nimport \"./Rows.sol\";\ncontract Root {\n  function run(uint256 x) public virtual {}\n  modifier only(address who) { _; }\n}\ncontract Left is Root {\n  function run(uint256 x) public virtual override {}\n}\ncontract Right is Root {\n  function run(uint256 x) public virtual override {}\n  function show(uint256 x) internal {}\n  function show(address x) internal {}\n  function show(string memory x) internal {}\n  function show(uint256 x, bool y) internal {}\n}\ninterface Stop { function stop() external; }\ncontract Stopped {\n  function stop() public virtual {}\n  function each(function(uint256) pure returns (uint256) f) internal returns (uint256) {}\n  function each(function(address) pure returns (uint256) f) internal returns (uint256) {}\n}\n",
            ),
            (
                "Other.sol",
                "pragma solidity ^0.8.0;\ncontract Other {\n  function send(address to, uint256 x) public {}\n  function add(uint256 x) public {}\n  function show(bytes memory x) public {}\n}\n",
            ),
        ],
    )?;
    for (body, expected) in [
        ("show(1);", &["show Base.sol:12"][..]),
        ("show(msg.sender);", &["show Base.sol:13"]),
        ("show(\"text\");", &["show Base.sol:14"]),
        ("show(1, true);", &["show Base.sol:15"]),
        ("show(row.owner);", &["show Base.sol:13"]),
        ("show(rows[1].id);", &["show Base.sol:12"]),
        ("show(half(1));", &["half Rows.sol:4", "show Base.sol:12"]),
        ("super.run(1);", &["run Base.sol:11"]),
        ("Left.run(1);", &["run Base.sol:8"]),
        ("row.add(1);", &["add Rows.sol:6"]),
        (
            "row.add(1).add(bytes32(0));",
            &["add Rows.sol:6", "add Rows.sol:7"],
        ),
        ("rows[1].id.twice();", &["twice Rows.sol:8"]),
        ("RowLib.add(row, 1);", &["add Rows.sol:6"]),
        ("token.send(address(1), 1);", &["send Rows.sol:13"]),
        ("payable(msg.sender).send(1);", &[]),
        ("list.push(1);", &[]),
        ("msg.sender.add(1);", &[]),
        ("emit RowLib.Done(1);", &["Done Rows.sol:10"]),
        ("revert RowLib.Failed(1);", &["Failed Rows.sol:9"]),
        ("Amount.wrap(1);", &[]),
        // The grammar puts what stands in front of the call into the callee.
        (
            "bool y = x == 1 || !token.send(msg.sender, 1);",
            &["send Rows.sol:13"],
        ),
        (
            "show(x == 1 ? 1 : half(1));",
            &["half Rows.sol:4", "show Base.sol:12"],
        ),
        (
            "show(each(half));",
            &["each Base.sol:20", "half Rows.sol:4", "show Base.sol:12"],
        ),
        ("each(other);", &["each Base.sol:21"]),
        ("super.stop();", &["stop Base.sol:19"]),
        // Constants and enumeration values are read through their owner.
        ("uint256 y = Limits.MOST;", &["MOST Rows.sol:15"]),
        (
            "Grade y = Grade.Good;",
            &["Good Rows.sol:16", "Grade Rows.sol:16"],
        ),
        (
            "bool y = Limits.Mode.Fast == Limits.Mode.Slow;",
            &["Fast Rows.sol:15", "Slow Rows.sol:15"],
        ),
        ("show(LEAST);", &["LEAST Rows.sol:17", "show Base.sol:12"]),
        ("LEAST.twice();", &["LEAST Rows.sol:17", "twice Rows.sol:8"]),
        ("missing.MOST;", &[]),
        ("Missing.MOST;", &[]),
        ("bool y = x == 1 || missing.show(1);", &[]),
    ] {
        let source = format!(
            "pragma solidity ^0.8.0;\nimport {{Row, RowLib, Token, Amount, half, Limits, Grade, LEAST}} from \"./Rows.sol\";\nimport {{Left, Right, Stop, Stopped}} from \"./Base.sol\";\ncontract Use is Left, Right, Stopped, Stop {{\n  using RowLib for Row;\n  using RowLib for uint256;\n  mapping(uint256 => Row) rows;\n  Row row;\n  Token token;\n  uint256[] list;\n  function run(uint256 x) public override(Left, Right) {{}}\n  function stop() public override(Stopped, Stop) {{}}\n  function other(address x) internal pure returns (uint256) {{}}\n  function start(uint256 x) external {{ {body} }}\n}}\n"
        );
        write(&root, &[("Use.sol", &source)])?;
        let mut found = targets(&root, "Use.start")?;
        // Reads of the state variables of `Use` itself.
        found.retain(|target| !target.contains(" Use.sol:"));
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{body}");
    }
    // Generated sources nest thousands of expressions; the calls beside them stay known.
    let source = format!(
        "import \"./Rows.sol\";\ncontract Deep {{\n  {}uint256{} all;\n  function deep(uint256 x) public {{\n    x = {}half(x);\n    x = {}x{};\n    x = x{};\n    half(2);\n  }}\n}}\n",
        "mapping(uint256 => ".repeat(20000),
        ")".repeat(20000),
        "x + ".repeat(5000),
        "half(".repeat(3000),
        ")".repeat(3000),
        ".a(1)".repeat(3000),
    );
    write(&root, &[("Deep.sol", &source)])?;
    assert_eq!(targets(&root, "Deep.deep")?, ["half Rows.sol:4"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Solidity: what a base outside the tree can change is inferred, visibility and types keep
/// functions of one name apart, and declarations that lead back to themselves end.
#[test]
fn solidity_declarations_bound_what_is_exact() -> TestResult {
    let root = support::exclusive_dir("receiver-solidity-bounds")?;
    write(
        &root,
        &[
            (
                "Lib.sol",
                "library TokenLib {\n  function total(Token t) internal {}\n  function same(Token t) internal {}\n}\ncontract Token {\n  uint256 total;\n  uint256 public open;\n  function half(uint256 x) private {}\n  function put(mapping(address => uint256) storage m) internal {}\n  function put(mapping(uint256 => uint256) storage m) internal {}\n  function each(function(uint256) external f) internal {}\n  function each(uint256 x) internal {}\n  function save(uint256 id, address to) public {}\n  function save(address to, uint256 id, bool now_) public {}\n}\nfunction half(uint256 x) {}\nfunction free(Kind k) pure {}\nenum Kind { One }\nusing {free} for Kind global;\n",
            ),
            (
                "Loop.sol",
                "contract One is Two, Three { function run() public {} }\ncontract Two is One, Three {}\ncontract Three is One, Two {}\ncontract Self is Self.Inner {}\ncontract Typed { Token Token; function Pair(Pair p) public {} function Pair(Pair q, uint256 x) public {} function go() public { Token.save(1, msg.sender); Pair(1); } }\nAmount constant Amount = 1;\n",
            ),
        ],
    )?;
    for (head, body, expected) in [
        ("", "half(1);", &["half Lib.sol:16"][..]),
        ("", "a.total();", &["total Lib.sol:2"]),
        ("", "a.open();", &["open Lib.sol:7"]),
        ("", "put(first);", &["put Lib.sol:9"]),
        ("", "put(second);", &["put Lib.sol:10"]),
        ("", "each(f(1));", &["each Lib.sol:11?", "each Lib.sol:12?"]),
        ("", "a.save({to: msg.sender, id: 1});", &["save Lib.sol:13"]),
        (
            "",
            "a.save({now_: true, id: 1, to: msg.sender});",
            &["save Lib.sol:14"],
        ),
        ("", "k.free();", &["free Lib.sol:17"]),
        ("", "M.half(1);", &["half Lib.sol:16"]),
        ("", "a.same();", &["same Lib.sol:3"]),
        ("", "own(1);", &["own Use.sol:4"]),
        // `Missing` may declare or override them.
        ("Missing, ", "save(1, msg.sender);", &["save Lib.sol:13?"]),
        (
            "Missing, ",
            "super.save(1, msg.sender);",
            &["save Lib.sol:13?"],
        ),
        ("Missing, ", "half(1);", &["half Lib.sol:16?"]),
        ("Missing, ", "own(1);", &["own Use.sol:4"]),
    ] {
        let source = format!(
            "import \"./Lib.sol\";\nimport * as M from \"./Lib.sol\";\ncontract Use is {head}Token {{\n  function own(uint256 x) public {{}}\n  using M.TokenLib for Token;\n  mapping(address => uint256) first;\n  mapping(uint256 => uint256) second;\n  Token a;\n  Kind k;\n  function start(function(uint256) external returns (uint256) f) external {{ {body} }}\n}}\n"
        );
        write(&root, &[("Use.sol", &source)])?;
        let mut found = targets(&root, "Use.start")?;
        found.retain(|target| !target.contains(" Use.sol:") || target.starts_with("own "));
        found.sort();
        found.dedup();
        assert_eq!(found, expected, "{head}{body}");
    }
    // Two projects map one prefix to a directory of their own.
    write(
        &root,
        &[
            ("one/remappings.txt", "@oz/=lib/oz/\n"),
            (
                "one/lib/oz/Safe.sol",
                "library Safe { function go() internal {} }\n",
            ),
            ("two/remappings.txt", "@oz/=lib/oz/\n"),
            (
                "two/lib/oz/Safe.sol",
                "library Safe { function go() internal {} }\n",
            ),
            (
                "one/src/A.sol",
                "import \"@oz/Safe.sol\";\ncontract First { function a() public { Safe.go(); } }\n",
            ),
            (
                "two/src/B.sol",
                "import \"@oz/Safe.sol\";\ncontract Second { function b() public { Safe.go(); } }\n",
            ),
        ],
    )?;
    assert_eq!(targets(&root, "First.a")?, ["go one/lib/oz/Safe.sol:1"]);
    assert_eq!(targets(&root, "Second.b")?, ["go two/lib/oz/Safe.sol:1"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// SQL: readers and writers of a table are told apart, a schema and the own file decide between
/// tables of one name, triggers lead to their function.
#[test]
fn sql_names_reach_the_table_of_their_schema() -> TestResult {
    let root = support::exclusive_dir("receiver-sql-tables")?;
    write(
        &root,
        &[
            (
                "db/shop.sql",
                "CREATE TABLE shop.orders (id int, total numeric(10, 2));\nCREATE TABLE audit (id int);\nCREATE FUNCTION touch() RETURNS trigger LANGUAGE plpgsql AS $$\nBEGIN\n  INSERT INTO audit VALUES (1);\nEND $$;\nCREATE TRIGGER stamp AFTER UPDATE ON shop.orders EXECUTE FUNCTION touch();\nCREATE VIEW shop.open AS WITH audit AS (SELECT * FROM shop.orders) SELECT * FROM audit;\n",
            ),
            (
                "db/old.sql",
                "SET search_path = 'archive';\nCREATE TABLE orders (id int);\nCREATE TABLE own (id int);\nCREATE VIEW recent AS SELECT * FROM orders JOIN own ON true;\n",
            ),
            ("db/other.sql", "CREATE TABLE own (id int);\n"),
        ],
    )?;
    // A target in the file of the symbol can be named by its line alone.
    let inside = |name: &str, file: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let mut found: Vec<String> = targets(&root, name)?
            .into_iter()
            .map(|target| target.replace(" :", &format!(" {file}:")))
            .collect();
        found.sort();
        Ok(found)
    };
    assert_eq!(inside("touch", "db/shop.sql")?, ["audit db/shop.sql:2"]);
    assert_eq!(
        inside("stamp", "db/shop.sql")?,
        ["orders db/shop.sql:1", "touch db/shop.sql:3"]
    );
    assert_eq!(inside("open", "db/shop.sql")?, ["orders db/shop.sql:1"]);
    assert_eq!(
        inside("recent", "db/old.sql")?,
        ["orders db/old.sql:2", "own db/old.sql:3"]
    );
    for (sql, expected) in [
        ("SELECT * FROM shop.orders", &["orders db/shop.sql:1"][..]),
        ("SELECT * FROM archive.orders", &["orders db/old.sql:2"]),
        ("SELECT * FROM public.audit", &["audit db/shop.sql:2"]),
        // No definition states this schema: one without a schema is a guess.
        ("SELECT * FROM cold.orders", &[]),
        ("SELECT * FROM cold.audit", &["audit db/shop.sql:2"]),
        ("SELECT touch()", &["touch db/shop.sql:3"]),
        ("UPDATE audit SET id = 1", &["audit db/shop.sql:2"]),
        (
            "SELECT id\\nFROM audit\\nWHERE id = 1",
            &["audit db/shop.sql:2"],
        ),
        ("update the audit from here", &[]),
    ] {
        let source = format!("package q\n\nfunc Run() string {{ return \"{sql}\" }}\n");
        write(&root, &[("q/run.go", &source)])?;
        assert_eq!(targets(&root, "Run")?, expected, "{sql}");
    }
    write(
        &root,
        &[(
            "q/run.go",
            "package q\n\nfunc Run(shard string) string { return \"SELECT * FROM audit\" + shard }\n\nfunc Log() string { return `\nINSERT INTO audit (id)\nSELECT id FROM shop.orders` }\n",
        )],
    )?;
    assert_eq!(targets(&root, "Run")?, [""; 0]);
    let show = |name: &str| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let guess = "package q\n\nfunc Cold() string { return \"SELECT * FROM cold.audit\" }\n";
    write(&root, &[("q/cold.go", guess)])?;
    let shown = show("Cold")?;
    assert!(shown.contains("queries?"), "{shown}");
    let shown = show("audit")?;
    for expected in ["< Log q/run.go:6 writes", "< touch db/shop.sql:5 writes"] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    let shown = show("shop.orders")?;
    assert!(shown.contains("queries"), "{shown}");
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Like [`targets`] for names with blanks: the place is the first word that ends in a line.
fn spaced_targets(root: &Path, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let mut path = String::new();
    let mut found = Vec::new();
    for line in String::from_utf8(output.stdout)?.lines() {
        let Some(target) = line.trim_start().strip_prefix("> ") else {
            continue;
        };
        let words: Vec<&str> = target.split(' ').collect();
        let place = words.iter().enumerate().find_map(|(at, word)| {
            let (file, line) = word.rsplit_once(':')?;
            let line: u32 = line.trim_end_matches('?').parse().ok()?;
            Some((at, file, line, word.ends_with('?')))
        });
        let Some((at, file, line, guess)) = place else {
            continue;
        };
        if !file.is_empty() {
            file.clone_into(&mut path);
        }
        let name = words[..at].join(" ");
        let name = name.rsplit('.').next().unwrap_or(&name);
        let guess = if guess { "?" } else { "" };
        found.push(format!("{name} {path}:{line}{guess}"));
    }
    found.sort();
    Ok(found)
}

/// Robot Framework: steps, variables and decorators as Robot itself reads them.
#[test]
fn robot_steps_reach_keywords_and_variables() -> TestResult {
    let root = support::exclusive_dir("receiver-robot-steps")?;
    write(
        &root,
        &[
            (
                "base.resource",
                "*** Settings ***\nResource    deep.resource\n\n*** Variables ***\n${HOST}    shop\n${login}    me\n\n*** Keywords ***\nLogin\n    No Operation\nContinue\n    No Operation\nPick ${kind:long|short} List\n    No Operation\nWait ${n: int} Times\n    No Operation\n",
            ),
            (
                "deep.resource",
                "*** Variables ***\n${base-url}    http\n${base}    b\n@{ROWS}    1    2\n\n*** Keywords ***\nDeep Keyword\n    No Operation\n",
            ),
            (
                "Store.py",
                "from robot.api.deco import keyword, library\n\n__all__ = [\"plain\"]\n\n\ndef plain():\n    pass\n\n\ndef hidden():\n    pass\n",
            ),
            (
                "Marked.py",
                "from robot.api.deco import keyword, library\n\n\n@library(\n    scope=\"GLOBAL\",\n    auto_keywords=True,\n)\nclass Shop:\n    @keyword(\n        name=\"It's Open\",\n    )\n    def opened(self):\n        pass\n\n    @keyword(tags=[\"a\", \"b\"], name='Shut It')\n    def closed(self):\n        pass\n\n    def plain_one(self):\n        pass\n",
            ),
            ("tools/other.py", "def lost():\n    pass\n"),
            ("String.py", "def split_it():\n    pass\n"),
            (
                "away.resource",
                "*** Keywords ***\nSleep\n    No Operation\nFar Away\n    No Operation\n",
            ),
        ],
    )?;
    for (step, expected) in [
        ("Login", &["Login base.resource:9"][..]),
        ("Deep Keyword", &["Deep Keyword deep.resource:7"]),
        // A variable never means a keyword, and the other way round.
        ("Log    ${login}", &["login base.resource:6"]),
        ("Log    ${host}", &["HOST base.resource:5"]),
        (
            "Log    ${HOST.upper()} ${rows}[0]",
            &["HOST base.resource:5", "ROWS deep.resource:4"],
        ),
        ("Log    ${base-url}", &["base-url deep.resource:2"]),
        ("Log    \\${HOST} ${HOST${x}}", &[]),
        ("Log    \\\\${HOST}", &["HOST base.resource:5"]),
        ("VAR    ${mine}    ${HOST}", &["HOST base.resource:5"]),
        ("VAR    ${HOST}    1\n    Log    ${HOST}", &[]),
        (
            "${HOST}[a] =    Login\n    Log    ${HOST}",
            &["Login base.resource:9"],
        ),
        // Words that steer call nothing.
        ("IF    ${y}    CONTINUE", &[]),
        (
            "IF    ${y}    RETURN    ${HOST}    ELSE    Login",
            &["HOST base.resource:5", "Login base.resource:9"],
        ),
        // Embedded arguments with patterns and types.
        (
            "Pick long List",
            &["Pick ${kind:long|short} List base.resource:13"],
        ),
        ("Pick huge List", &[]),
        (
            "Pick ${x} List",
            &["Pick ${kind:long|short} List base.resource:13"],
        ),
        ("Wait 3 Times", &["Wait ${n: int} Times base.resource:15"]),
        // Python libraries.
        ("It's Open", &["opened Marked.py:12"]),
        ("Shut It", &["closed Marked.py:16"]),
        ("Plain One", &["plain_one Marked.py:19"]),
        ("Plain", &["plain Store.py:6"]),
        ("Hidden", &[]),
        ("Lost", &[]),
        ("Split It", &[]),
        // Only the suites around a file may import it.
        ("Far Away", &["Far Away away.resource:4?"]),
        ("Sleep    1s", &[]),
    ] {
        let source = format!(
            "*** Settings ***\nResource    base.resource\nLibrary    Store.py\nLibrary    Marked.py\nLibrary    tools.other.Missing\nLibrary    String\n\n*** Keywords ***\nRun ${{x}} It\n    {step}\n"
        );
        write(&root, &[("use.robot", &source)])?;
        let found = spaced_targets(&root, "Run ${x} It")?;
        assert_eq!(found, expected, "{step}");
    }
    write(
        &root,
        &[(
            "german.robot",
            "*** Einstellungen ***\nRessource    base.resource\nTestvorbereitung    Login\n\n*** Testfälle ***\nLaden\n    Angenommen Deep Keyword\n",
        )],
    )?;
    assert_eq!(
        spaced_targets(&root, "Laden")?,
        ["Deep Keyword deep.resource:7"]
    );
    // Nesting has no limit that a file could break.
    let nested = format!(
        "*** Keywords ***\nDeep\n    {}Login\nLogin\n    No Operation\n",
        "Run Keyword    ".repeat(20000)
    );
    write(&root, &[("nested.robot", &nested)])?;
    assert_eq!(spaced_targets(&root, "Deep")?, ["Login nested.robot:4"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn apex_overloads_follow_the_types_of_the_arguments() -> TestResult {
    let root = support::exclusive_dir("receiver-apex-overloads")?;
    write(
        &root,
        &[(
            "Kinds.cls",
            "public virtual class Kinds {\n  public virtual class Base {}\n  public class One extends Base {}\n  public class Two extends Base {}\n  public class Broken extends Exception {}\n}\n",
        )],
    )?;
    // Each pair of overloads stands in the lines 2 and 3; `?` marks a guess.
    for (first, second, argument, expected) in [
        ("Integer", "Boolean", "x << 2", &["f use.cls:2"][..]),
        ("Integer", "Boolean", "x < 2", &["f use.cls:3"]),
        ("Integer", "Decimal", "b ? 1 : 2.5", &["f use.cls:3"]),
        (
            "Kinds.One",
            "Kinds.Base",
            "b ? new Kinds.One() : null",
            &["f use.cls:2"],
        ),
        ("Kinds.Base", "Object", "new Kinds.Two()", &["f use.cls:2"]),
        ("Object", "SObject", "answer", &["f use.cls:2"]),
        (
            "Account",
            "List<SObject>",
            "[SELECT Id FROM Account]",
            &["f use.cls:3"],
        ),
        (
            "Account",
            "Object",
            "[SELECT Id FROM Account]",
            &["f use.cls:2"],
        ),
        ("PageReference", "Object", "Page.Shelves", &["f use.cls:2"]),
        (
            "SObjectField",
            "DisplayType",
            "Schema.DisplayType.STRING",
            &["f use.cls:3"],
        ),
        (
            "SObjectField",
            "SObjectType",
            "Account.SObjectType",
            &["f use.cls:3"],
        ),
        ("Double", "Object", "2.5", &["f use.cls:2"]),
        ("String", "Integer", "s.charAt(0)", &["f use.cls:3"]),
        (
            "Iterable<String>",
            "List<String>",
            "new List<String>()",
            &["f use.cls:3"],
        ),
        (
            "String",
            "Exception",
            "new Kinds.Broken('x')",
            &["f use.cls:3"],
        ),
        ("String", "Type", "Kinds.One.class", &["f use.cls:3"]),
        ("Id", "Boolean", "s", &["f use.cls:2"]),
        ("ns.Part", "Object", "new ns.Whole()", &["f use.cls:2?"]),
        (
            "String",
            "Boolean",
            "away.load()",
            &["f use.cls:2?", "f use.cls:3?"],
        ),
    ] {
        let source = format!(
            "public class Use {{\n  void f({first} v) {{}}\n  void f({second} v) {{}}\n  void run(Integer x, String s, Boolean b, HttpResponse answer) {{\n    f({argument});\n  }}\n}}\n"
        );
        write(&root, &[("use.cls", &source)])?;
        let mut found = spaced_targets(&root, "Use.run")?;
        found.retain(|target| target.starts_with("f "));
        assert_eq!(found, expected, "{first}, {second}: {argument}");
    }
    // A chain of calls costs its length, not the double for every link.
    let chain = format!(
        "public class Use {{\n  void f(String v) {{}}\n  void run(String s) {{\n    f(s{});\n  }}\n}}\n",
        ".trim()".repeat(70)
    );
    write(&root, &[("use.cls", &chain)])?;
    assert_eq!(targets(&root, "Use.run")?, ["f use.cls:2"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Lines of the targets that `Use` in `use.ps1` reaches by a name, with `?` for a guessed call.
fn powershell_targets(root: &Path, source: &str, name: &str) -> Result<String, Box<dyn Error>> {
    write(root, &[("use.ps1", source)])?;
    let found = spaced_targets(root, "Use")?;
    let wanted = format!("{name} ");
    let mut lines: Vec<&str> = found
        .iter()
        .filter(|target| target.to_lowercase().starts_with(&wanted.to_lowercase()))
        .filter_map(|target| target.rsplit('/').next()?.split(' ').next_back())
        .collect();
    lines.sort_unstable();
    Ok(lines.join(" "))
}

const SHELL_CLASSES: &str = "class Item {
  [string]$Name
  [void]Go() { }
}
class Box {
  [Item[]]$Items
  [int]$Count
  [void]Go() { }
}
class Base {
  [void]Put([int]$n) { }
  [void]Put([object]$n) { }
}
class Kid : Base {
  [void]Put([string]$n) { }
  [void]Size([int32]$n) { }
  [void]Size([long]$n) { }
  [void]Many([object]$a) { }
  [void]Many([object]$a, [object]$b) { }
}
";

#[test]
fn powershell_values_keep_their_type_on_the_way() -> TestResult {
    let root = support::exclusive_dir("receiver-powershell-values")?;
    for (body, name, expected) in [
        ("$boxes | % { $_.Go() }", "Go", "use.ps1:8"),
        (
            "$boxes | % { [Item]::new() } | % { $_.Go() }",
            "Go",
            "use.ps1:3",
        ),
        ("$boxes | % { $_.Items } | % { $_.Go() }", "Go", "use.ps1:3"),
        ("$boxes | % Items | % { $_.Go() }", "Go", "use.ps1:3"),
        (
            "$boxes | Select-Object -ExpandProperty Items | % { $_.Go() }",
            "Go",
            "use.ps1:3",
        ),
        (
            "$boxes | Select-Object -First 1 | % { $_.Go() }",
            "Go",
            "use.ps1:8",
        ),
        ("$boxes | Select-Object Name | % { $_.Go() }", "Go", ""),
        // Blocks that set `$_` to something else.
        ("$boxes | % { try { } catch { $_.Go() } }", "Go", ""),
        ("$boxes | % { switch ($x) { 1 { $_.Go() } } }", "Go", ""),
        ("$boxes | % { $x | Sort-Object { $_.Go() } }", "Go", ""),
        (
            "$boxes | % { $x | Select-Object @{ e = { $_.Go() } } }",
            "Go",
            "",
        ),
        (
            "$boxes | % { $_.Items.Where({ $_.Go() }) }",
            "Go",
            "use.ps1:3",
        ),
        ("$box.Items.ForEach{ $_.Go() }", "Go", "use.ps1:3"),
        // A list has members of its own.
        ("$boxes.Count", "Count", ""),
        ("$boxes[0].Count", "Count", "use.ps1:7"),
        ("$boxes.Items.Go()", "Go", "use.ps1:3"),
        ("[Box].Count", "Count", ""),
        // Overloads of the class and its bases, in every spelling of a type.
        ("[Kid]::new().Put(1)", "Put", "use.ps1:11"),
        ("[Kid]::new().Put('x')", "Put", "use.ps1:15"),
        ("[Kid]::new().Put($box)", "Put", "use.ps1:12"),
        ("[Kid]::new().Size(5)", "Size", "use.ps1:16"),
        ("[Kid]::new().Size(5L)", "Size", "use.ps1:17"),
        ("[Kid]::new().Size(3000000000)", "Size", "use.ps1:17"),
        (
            "[Kid]::new().Many($s -replace 'a', 'b')",
            "Many",
            "use.ps1:19",
        ),
        (
            "$s = Get-Raw; $s = $s.Replace('a', 'b'); $s = $s.Trim(); $s = $s.ToLower(); $s = $s.Trim(); $s = $s.Trim(); $s = $s.Trim(); $s.Go()",
            "Go",
            "",
        ),
        (
            "$b = [Item]::new(); [Dictionary[string, int]]$b = @{}; $b.Go()",
            "Go",
            "",
        ),
        (
            "$b = New-Object Item(1, 2)\n  $b.\n    Go()",
            "Go",
            "use.ps1:3",
        ),
        ("$button.Add_Click({ $this.Go() })", "Go", ""),
    ] {
        let source =
            format!("{SHELL_CLASSES}function Use([Box[]]$boxes, [Box]$box) {{\n  {body}\n}}\n");
        let found = powershell_targets(&root, &source, name)?;
        assert_eq!(found, expected, "{body}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn powershell_commands_come_from_the_session() -> TestResult {
    let root = support::exclusive_dir("receiver-powershell-commands")?;
    write(
        &root,
        &[
            ("a.ps1", "function Get-Conf { }\nfunction Get-One { }\n"),
            ("b.ps1", "function Get-Conf { }\n"),
            (
                "Shop.psd1",
                "@{ ModuleVersion = '1'; RootModule = 'Shop.psm1'; FunctionsToExport = '*' }\n",
            ),
            (
                "Shop.psm1",
                "function Get-Order { }\nfunction Get-Rest { }\nfunction Get-Hidden { }\nExport-ModuleMember -Function Get-Order, Get-Rest\n",
            ),
            (
                "None.psd1",
                "@{ ModuleVersion = '1'; RootModule = 'None.psm1'; FunctionsToExport = @() }\n",
            ),
            ("None.psm1", "function Get-None { }\n"),
        ],
    )?;
    for (head, body, name, expected) in [
        // The last one stays.
        (". ./a.ps1; . ./b.ps1", "Get-Conf", "Get-Conf", "b.ps1:1"),
        ("function A {}\nfunction A {}", "A", "A", "use.ps1:2"),
        (
            "if ($x) { function A {} }\nelse { function A {} }",
            "A",
            "A",
            "use.ps1:1? use.ps1:2?",
        ),
        (
            "Import-Module ./Shop.psd1",
            "Get-Order",
            "Get-Order",
            "Shop.psm1:1",
        ),
        ("Import-Module ./Shop.psd1", "Get-Hidden", "Get-Hidden", ""),
        (
            "Import-Module ./Shop.psd1 -Function Get-Order",
            "Get-Order",
            "Get-Order",
            "Shop.psm1:1",
        ),
        (
            "Import-Module ./Shop.psd1 -Prefix My",
            "Get-MyOrder",
            "Get-Order",
            "Shop.psm1:1",
        ),
        ("Import-Module ./None.psd1", "Get-None", "Get-None", ""),
        ("", "Write-Host x(Get-One)", "Get-One", "a.ps1:2?"),
        (
            "",
            "Write-Host \u{201c}don't stop\u{201d}; Get-One",
            "Get-One",
            "a.ps1:2?",
        ),
        (
            "",
            "Should -Invoke Get-One -Exactly 1",
            "Get-One",
            "a.ps1:2",
        ),
        ("", "Mock -Verifiable Get-One { }", "Get-One", "a.ps1:2"),
        ("", ". Get-One", "Get-One", "a.ps1:2?"),
        (
            "[ValidateSet('a', 'b')]$script:Kinds = 'a'",
            "$script:Kinds",
            "Kinds",
            "use.ps1:1",
        ),
        (
            "[Dictionary[string,  Menü]]::new()\nfunction Later { }",
            "Later",
            "Later",
            "use.ps1:2",
        ),
        (
            "function Set-It {\n  [Alias('si2')]\n  param()\n  [void]$x.Foo()\n}",
            "si2",
            "Set-It",
            "use.ps1:1",
        ),
    ] {
        let source = format!("{head}\nfunction Use {{\n  {body}\n}}\n");
        let found = powershell_targets(&root, &source, name)?;
        assert_eq!(found, expected, "{head}: {body}");
    }
    // A stub of a test is no answer for the script that it loads.
    write(
        &root,
        &[
            ("Stamp.ps1", "function Get-Stamp { Get-Clock }\n"),
            (
                "Stamp.Tests.ps1",
                "function Get-Clock { }\n. $PSScriptRoot/Stamp.ps1\n",
            ),
        ],
    )?;
    assert!(spaced_targets(&root, "Get-Stamp")?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn powershell_modules_of_many_files_stay_fast() -> TestResult {
    let root = support::exclusive_dir("receiver-powershell-many")?;
    fs::create_dir_all(root.join("parts"))?;
    for number in 0..800 {
        let calls: String = (0..40)
            .map(|call| {
                format!(
                    "  Get-Part{} -A 1\n  Write-Host {call}\n",
                    (number + call) % 800
                )
            })
            .collect();
        fs::write(
            root.join(format!("parts/p{number}.ps1")),
            format!("function Get-Part{number} {{\n{calls}}}\n"),
        )?;
    }
    let assignments: String = (0..8_000)
        .map(|number| format!("$v{number} = {number}\n$x = $v{number}\n"))
        .collect();
    write(
        &root,
        &[
            (
                "all.psm1",
                "Get-ChildItem $PSScriptRoot/parts/*.ps1 | ForEach-Object { . $_.FullName }\n",
            ),
            ("values.ps1", &assignments),
        ],
    )?;
    let start = std::time::Instant::now();
    let found = spaced_targets(&root, "Get-Part7")?;
    assert!(
        found.contains(&"Get-Part8 parts/p8.ps1:1".to_owned()),
        "{found:?}"
    );
    // A debug build under load needs a few seconds; the square of the files took minutes.
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
    fs::remove_dir_all(root)?;
    Ok(())
}
