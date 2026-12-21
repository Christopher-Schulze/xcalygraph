//! Rust macro invocations and function calls occupy separate source namespaces.

mod support;

use std::error::Error;
use std::fs;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

#[test]
fn rust_calls_preserve_their_macro_or_value_namespace() -> Result<(), Box<dyn Error>> {
    let builtin = "fn write() {}\nfn helper() {}\n\
        fn entry(output: &mut String) -> std::fmt::Result {\n\
        use std::fmt::Write as _;\nhelper();\nwrite!(output, \"x\")\n}\n";
    let shared = "fn route() -> u8 { 1 }\n\
        macro_rules! route { () => { 2 } }\n\
        fn macro_entry() -> u8 { route!() }\n\
        fn function_entry() -> u8 { route() }\n";
    let local = "macro_rules! route { () => { 2 } }\n\
        fn entry() -> u8 { let route = || 1; route!() }\n";
    for (label, source, caller, target, line) in [
        ("builtin", builtin, "entry", "helper", 2),
        ("macro", shared, "macro_entry", "route", 2),
        ("function", shared, "function_entry", "route", 1),
        ("local", local, "entry", "route", 1),
    ] {
        let fixture = support::exclusive_dir("rust-call-namespace")?;
        fs::write(fixture.join("lib.rs"), source)?;
        let output = support::command(BINARY, &fixture)
            .args(["show", caller, "--all", "-C"])
            .arg(&fixture)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(
            output.status.success(),
            "{label}: {text}, {:?}",
            output.stderr
        );
        let edges: Vec<_> = text.lines().filter(|line| line.starts_with("> ")).collect();
        assert_eq!(edges.len(), 1, "{label}: {text}");
        assert!(
            edges[0].starts_with(&format!("> {target} ")),
            "{label}: {text}"
        );
        assert!(edges[0].ends_with(&format!(":{line}")), "{label}: {text}");
        fs::remove_dir_all(fixture)?;
    }
    Ok(())
}

#[test]
fn rust_paths_follow_module_reexports_across_crates() -> Result<(), Box<dyn Error>> {
    let fixture = support::exclusive_dir("rust-reexports")?;
    for (path, content) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\", \"facade\", \"other\"]\n",
        ),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a-core\"\nversion = \"0.1.0\"\n",
        ),
        (
            "a/src/lib.rs",
            "mod inner;\npub mod glob_source;\npub use crate::inner::Thing;\npub use self::glob_source::*;\npub use crate::inner::Thing as Renamed;\npub use external_dep::*;\n",
        ),
        (
            "a/src/inner.rs",
            "pub struct Thing;\nimpl Thing {\n    pub fn new() -> Thing { Thing }\n    pub fn run(&self) -> usize { 1 }\n}\n",
        ),
        (
            "a/src/glob_source.rs",
            "pub struct Globbed;\nimpl Globbed { pub fn make() -> Globbed { Globbed } }\n",
        ),
        (
            "other/Cargo.toml",
            "[package]\nname = \"other\"\nversion = \"0.1.0\"\n",
        ),
        (
            "other/src/lib.rs",
            "pub struct Thing;\nimpl Thing {\n    pub fn new() -> Thing { Thing }\n    pub fn run(&self) -> usize { 2 }\n}\n",
        ),
        (
            "facade/Cargo.toml",
            "[package]\nname = \"facade\"\nversion = \"0.1.0\"\n",
        ),
        (
            "facade/src/lib.rs",
            "pub extern crate a_core as core_api;\n",
        ),
        (
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\n",
        ),
        (
            "b/src/lib.rs",
            "extern crate a_core as renamed_crate;\nuse a_core::Thing;\n\
            pub fn via_use() -> usize { Thing::new().run() }\n\
            pub fn via_facade() -> usize { facade::core_api::Thing::new().run() }\n\
            pub fn via_extern() -> usize { renamed_crate::Thing::new().run() }\n\
            pub fn via_rename() -> usize { a_core::Renamed::new().run() }\n\
            pub fn via_glob() -> a_core::Globbed { a_core::Globbed::make() }\n\
            pub fn via_external_glob() { a_core::Missing::new(); }\n",
        ),
    ] {
        let file = fixture.join(path);
        fs::create_dir_all(file.parent().ok_or("parent")?)?;
        fs::write(file, content)?;
    }
    for (caller, target, line) in [
        ("via_use", "Thing::new", "a/src/inner.rs:3"),
        ("via_facade", "Thing::new", "a/src/inner.rs:3"),
        ("via_extern", "Thing::new", "a/src/inner.rs:3"),
        ("via_rename", "Thing::new", "a/src/inner.rs:3"),
        ("via_glob", "Globbed::make", "a/src/glob_source.rs:2"),
    ] {
        let output = support::command(BINARY, &fixture)
            .args(["show", caller, "--all", "-C"])
            .arg(&fixture)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(output.status.success(), "{caller}: {text}");
        assert!(
            text.contains(&format!("> {target} {line}")),
            "{caller}: {text}"
        );
        assert!(!text.contains("other/src"), "{caller}: {text}");
    }
    let output = support::command(BINARY, &fixture)
        .args(["show", "via_external_glob", "--all", "-C"])
        .arg(&fixture)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    assert!(!text.contains("new"), "{text}");
    fs::remove_dir_all(fixture)?;
    Ok(())
}

#[test]
fn rust_pattern_names_shadow_only_their_arm() -> Result<(), Box<dyn Error>> {
    let fixture = support::exclusive_dir("rust-pattern-names")?;
    fs::write(
        fixture.join("lib.rs"),
        "pub struct Item;\nimpl Item { pub fn size(&self) -> usize { 1 } }\n\
        pub enum Value { Str(String), Other(String), One(Item) }\n\
        impl Value { pub fn size(&self) -> usize { 0 } pub fn twin(&self) -> Value { Value::Str(String::new()) } }\n\
        pub fn in_arm(value: Value) -> usize { match value { Value::Str(value) => value.size(), _ => 0 } }\n\
        pub fn in_alternation(value: Value) -> usize { match value { Value::Str(value) | Value::Other(value) => value.size(), _ => 0 } }\n\
        pub fn after_match(value: Value) -> usize { match &value { Value::Str(value) => 0, _ => 0 }; value.size() }\n\
        pub fn after_alternation(value: Value) -> usize { match &value { Value::Str(value) | Value::Other(value) => 0, _ => 0 }; value.size() }\n\
        pub fn in_consequence(value: Value) -> usize { if let Value::Str(value) = value.twin() { value.size() } else { 0 } }\n\
        pub fn in_else(value: Value) -> usize { if let Value::Str(inner) = value.twin() { 0 } else { value.size() } }\n\
        pub fn let_else(value: Value) -> usize { let Value::Str(value) = value.twin() else { return value.size() }; value.size() }\n",
    )?;
    for (caller, wanted, wanted_twin) in [
        ("in_arm", false, false),
        ("in_alternation", false, false),
        ("after_match", true, false),
        ("after_alternation", true, false),
        ("in_consequence", false, true),
        ("in_else", true, true),
        ("let_else", true, true),
    ] {
        let output = support::command(BINARY, &fixture)
            .args(["show", caller, "--all", "-C"])
            .arg(&fixture)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        assert!(output.status.success(), "{caller}: {text}");
        assert_eq!(text.contains("> Value::size"), wanted, "{caller}: {text}");
        assert_eq!(
            text.contains("Value::twin"),
            wanted_twin,
            "{caller}: {text}"
        );
    }
    fs::remove_dir_all(fixture)?;
    Ok(())
}

fn rust_root(label: &str, files: &[(&str, &str)]) -> std::io::Result<std::path::PathBuf> {
    let root = support::exclusive_dir(label)?;
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )?;
    for (path, content) in files {
        let path = root.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }
    Ok(root)
}

fn outgoing(root: &std::path::Path, name: &str) -> Result<String, Box<dyn std::error::Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "-C"])
        .arg(root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn self_super_and_crate_calls_resolve() -> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-relative",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub fn root_fn() -> i32 { 1 }\npub fn sup_inline() -> i32 { 2 }\npub fn calls_self() -> i32 { self::root_fn() }\npub fn calls_crate() -> i32 { crate::root_fn() }\nmod inner {\n    pub fn own() -> i32 { 3 }\n    pub fn calls_inline_self() -> i32 { self::own() }\n    pub fn calls_inline_super() -> i32 { super::sup_inline() }\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        super::root_fn();\n    }\n}\n",
            ),
            (
                "src/a/mod.rs",
                "pub mod b;\npub fn parent_fn() -> i32 { 1 }\n",
            ),
            (
                "src/a/b.rs",
                "pub fn calls_parent() -> i32 { super::parent_fn() }\n",
            ),
        ],
    )?;
    for (name, want) in [
        ("calls_self", "> root_fn src/lib.rs"),
        ("calls_crate", "> root_fn src/lib.rs"),
        ("calls_inline_self", "> inner::own src/lib.rs"),
        ("calls_inline_super", "> sup_inline src/lib.rs"),
        ("calls_parent", "> parent_fn src/a/mod.rs"),
    ] {
        let text = outgoing(&root, name)?;
        assert!(text.contains(want), "{name}: {text}");
    }
    let text = outgoing(&root, "root_fn")?;
    assert!(text.contains("tests::t"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn one_segment_modules_follow_their_reexports() -> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-one-segment",
        &[
            (
                "src/lib.rs",
                "pub mod a;\nuse crate::a as m;\npub fn direct() -> i32 { a::pick() }\npub fn imported() -> i32 { m::pick() }\n",
            ),
            ("src/a/mod.rs", "pub mod two;\npub use two::pick;\n"),
            ("src/a/two.rs", "pub fn pick() -> i32 { 1 }\n"),
        ],
    )?;
    for name in ["direct", "imported"] {
        let text = outgoing(&root, name)?;
        assert!(text.contains("pick src/a/two.rs"), "{name}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn an_explicit_reexport_shadows_a_glob() -> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-explicit-glob",
        &[
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub mod m;\npub fn check() -> i32 { m::pick() }\n",
            ),
            ("src/a.rs", "pub fn pick() -> i32 { 1 }\n"),
            ("src/b.rs", "pub fn pick() -> i32 { 2 }\n"),
            (
                "src/m.rs",
                "pub use crate::a::*;\npub use crate::b::pick;\n",
            ),
        ],
    )?;
    let text = outgoing(&root, "check")?;
    assert!(text.contains("pick src/b.rs"), "{text}");
    assert!(!text.contains("pick src/a.rs"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn a_self_method_is_no_self_path() -> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-self-method",
        &[(
            "src/lib.rs",
            "pub struct S;\nimpl S {\n    pub fn entry(&self) -> i32 { self.helper() }\n    fn helper(&self) -> i32 { 1 }\n}\npub fn helper() -> i32 { 2 }\npub fn free_entry() -> i32 { self::helper() }\n",
        )],
    )?;
    let text = outgoing(&root, "S.entry")?;
    assert!(text.contains("> S::helper src/lib.rs:4"), "{text}");
    let text = outgoing(&root, "free_entry")?;
    assert!(text.contains("> helper src/lib.rs:6"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn generic_parameters_and_bindings_do_not_reach_associated_types()
-> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-associated",
        &[(
            "src/lib.rs",
            "pub trait Provider { type I; }\npub struct Wrap<R>(R);\nimpl<R> Provider for Wrap<R> {\n    type I = R;\n}\npub struct Holder<I: Clone> {\n    pub value: I,\n}\npub struct Counter;\nimpl Iterator for Counter {\n    type Item = u32;\n    fn next(&mut self) -> Option<Self::Item> { None }\n}\npub fn items() -> impl Iterator<Item = u32> { Counter }\n",
        )],
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "Wrap::I", "--json", "-C"])
        .arg(&root)
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout)?;
    assert!(!text.contains("Holder"), "{text}");
    let text = outgoing(&root, "items")?;
    assert!(
        !text
            .lines()
            .any(|line| line.starts_with('>') && line.contains("Item")),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn loop_variables_take_the_element_type_of_declared_collections()
-> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-loop-element",
        &[
            (
                "src/lib.rs",
                "pub mod defs;\nuse defs::{FLAGS, Flag};\npub struct Plain;\nimpl Plain { pub fn run(&self) {} }\npub fn over_const() {\n    for flag in FLAGS.iter() {\n        flag.long_name();\n    }\n}\npub fn over_local(items: Vec<Plain>) {\n    for item in &items {\n        item.run();\n    }\n}\npub fn over_slice(items: &[Plain]) {\n    for item in items {\n        item.run();\n    }\n}\npub fn used(_: &dyn Flag) {}\n",
            ),
            (
                "src/defs.rs",
                "pub trait Flag { fn long_name(&self) -> &str; }\npub struct One;\nimpl Flag for One { fn long_name(&self) -> &str { \"one\" } }\npub const FLAGS: &[&dyn Flag] = &[&One];\n",
            ),
        ],
    )?;
    let text = outgoing(&root, "over_const")?;
    assert!(text.contains("long_name"), "{text}");
    for name in ["over_local", "over_slice"] {
        let text = outgoing(&root, name)?;
        assert!(text.contains("> Plain::run"), "{name}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn modules_below_an_explicit_binary_root_resolve() -> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-bin-path",
        &[
            (
                "crates/core/main.rs",
                "mod flags;\nfn main() { crate::flags::go(); }\n",
            ),
            (
                "crates/core/flags/mod.rs",
                "pub mod defs;\npub trait Flag { fn long_name(&self) -> &str; }\npub fn go() { defs::there(); }\n",
            ),
            (
                "crates/core/flags/defs.rs",
                "use crate::flags::Flag;\npub struct One;\nimpl Flag for One { fn long_name(&self) -> &str { \"one\" } }\npub fn there() {}\n",
            ),
        ],
    )?;
    let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
    fs::write(
        root.join("Cargo.toml"),
        format!("{manifest}\n[[bin]]\npath = \"crates/core/main.rs\"\nname = \"rg\"\n"),
    )?;
    let text = outgoing(&root, "main")?;
    assert!(
        text.contains("> go crates/core/flags/mod.rs") || text.contains("flags::go"),
        "{text}"
    );
    let text = outgoing(&root, "go")?;
    assert!(text.contains("there"), "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn explicit_target_directory_ending_in_src_keeps_its_module_root()
-> Result<(), Box<dyn std::error::Error>> {
    for directory in ["custom", "customsrc", "custom/src", "src"] {
        let root = rust_root("rust-explicit-suffix", &[])?;
        fs::create_dir_all(root.join(directory))?;
        fs::write(
            root.join(directory).join("main.rs"),
            "mod helper;\nfn main() { helper::do_work(); }\n",
        )?;
        fs::write(
            root.join(directory).join("helper.rs"),
            "pub fn do_work() {}\n",
        )?;
        let manifest = fs::read_to_string(root.join("Cargo.toml"))?;
        fs::write(
            root.join("Cargo.toml"),
            format!("{manifest}\n[[bin]]\nname = \"tool\"\npath = \"{directory}/main.rs\"\n"),
        )?;
        let text = outgoing(&root, "main")?;
        assert!(
            text.contains(&format!("> do_work {directory}/helper.rs")),
            "{directory}: {text}"
        );
        fs::remove_dir_all(root)?;
    }
    Ok(())
}

#[test]
fn shadowed_vec_does_not_prove_its_generic_argument_is_the_loop_element()
-> Result<(), Box<dyn std::error::Error>> {
    let root = rust_root(
        "rust-shadowed-vec",
        &[(
            "src/lib.rs",
            "pub struct A;\nimpl A { pub fn run(&self) {} }\n\
             pub struct B;\nimpl B { pub fn run(&self) {} }\n\
             pub mod custom {\n\
               pub struct Vec<T>(pub std::marker::PhantomData<T>);\n\
               impl<T> Vec<T> {\n\
                 pub fn run(&self) {}\n\
                 pub fn iter(&self) -> std::iter::Once<super::B> { std::iter::once(super::B) }\n\
               }\n\
               impl<T> IntoIterator for Vec<T> {\n\
                 type Item = super::B;\n\
                 type IntoIter = std::iter::Once<super::B>;\n\
                 fn into_iter(self) -> Self::IntoIter { std::iter::once(super::B) }\n\
               }\n\
               pub fn local(items: Vec<super::A>) { for item in items { item.run(); } }\n\
             }\n\
             pub mod imported {\n\
               use super::custom::Vec;\n\
               pub fn imported_check(items: Vec<super::A>) { for item in items { item.run(); } }\n\
             }\n\
             pub mod wildcard {\n\
               use super::custom::*;\n\
               pub fn wildcard_check(items: Vec<super::A>) { for item in items { item.run(); } }\n\
             }\n\
             pub mod shadow_std {\n\
               mod std { pub mod vec { pub use crate::custom::Vec; } }\n\
               pub fn shadow_std_check(items: std::vec::Vec<super::A>) { for item in items { item.run(); } }\n\
             }\n\
             pub mod standard {\n\
               use std::vec::Vec;\n\
               pub fn standard_check(items: Vec<super::A>) { for item in items { item.run(); } }\n\
               pub fn qualified(items: std::vec::Vec<super::A>) { for item in items { item.run(); } }\n\
             }\n\
             use custom::Vec;\n\
             pub static ROOT_ITEMS: Vec<A> = Vec(std::marker::PhantomData);\n\
             pub fn static_check() { for item in ROOT_ITEMS.iter() { item.run(); } }\n",
        )],
    )?;
    let mut compiler = support::command("rustc", &root);
    if let Some(rustup_home) = std::env::var_os("RUSTUP_HOME").or_else(|| {
        std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".rustup").into())
    }) {
        compiler.env("RUSTUP_HOME", rustup_home);
    }
    let compiler = compiler
        .args([
            "--crate-type",
            "lib",
            "--edition",
            "2021",
            "--emit",
            "metadata",
        ])
        .arg(root.join("src/lib.rs"))
        .arg("-o")
        .arg(root.join("proof.rmeta"))
        .output()?;
    assert!(
        compiler.status.success(),
        "fixture does not compile: {}",
        String::from_utf8_lossy(&compiler.stderr)
    );
    for name in [
        "local",
        "imported_check",
        "wildcard_check",
        "shadow_std_check",
        "static_check",
    ] {
        let text = outgoing(&root, name)?;
        assert!(!text.contains("> A::run"), "{name}: {text}");
        assert!(
            !text
                .lines()
                .any(|line| line.starts_with("> ") && line.contains("Vec::run")),
            "{name}: {text}"
        );
    }
    for name in ["standard_check", "qualified"] {
        let text = outgoing(&root, name)?;
        assert!(text.contains("> A::run"), "{name}: {text}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_type_uses_cover_qualified_paths_impls_and_imports() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-type-uses",
        &[
            (
                "src/lib.rs",
                "pub mod m; pub mod api; pub mod pair;\nuse crate::m::Thing;\npub struct Local;\nimpl Local {\n    pub fn new() -> Local { Local }\n}\npub fn entry() {\n    let _ = crate::m::Thing::make();\n    let _ = Local::new();\n}\n#[cfg(test)]\nmod tests {\n    use super::Local;\n    #[test]\n    fn t() { let _ = Local; }\n}\n",
            ),
            (
                "src/m.rs",
                "pub struct Thing;\nimpl Thing {\n    pub fn make() -> Thing { Thing }\n}\npub struct Shared;\n",
            ),
            ("src/api.rs", "pub use crate::m::Shared;\n"),
            (
                "src/pair.rs",
                "use crate::m::Shared as Other;\npub fn pair() -> usize {\n    use crate::m::Shared; Shared as usize\n}\npub fn other(_: Other) {}\n",
            ),
        ],
    )?;
    let show = |name: &str| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", name, "--all", "-C"])
            .arg(&root)
            .output()?;
        assert!(
            output.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    // The `use` line of a file that names the type elsewhere adds nothing, and neither does the
    // type's own `impl`.
    let thing = show("Thing")?;
    assert!(thing.contains("< entry src/lib.rs:8 uses"), "{thing}");
    assert!(!thing.contains("src/lib.rs:2"), "{thing}");
    let local = show("Local")?;
    assert!(local.contains("< entry :9 uses"), "{local}");
    assert!(local.contains("< tests::t :15 uses"), "{local}");
    for own in [":4", ":5", ":13"] {
        assert!(
            !local.lines().any(|line| line.contains("uses p::Local")
                && line.contains(&format!("src/lib.rs {own}"))),
            "{own}: {local}"
        );
    }
    // A re-export is the only trace of its file, so it stays; a `use` inside a function belongs
    // to that function, whatever the rest of the file names.
    let shared = show("Shared")?;
    assert!(shared.contains("src/api.rs:1"), "{shared}");
    assert!(shared.contains("< pair src/pair.rs:3 uses"), "{shared}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_generic_parameters_in_impl_headers_do_not_reach_associated_types()
-> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-impl-header-generics",
        &[(
            "src/lib.rs",
            "pub trait TextProvider<I> where I: AsRef<[u8]> {\n    type I: Iterator<Item = I>;\n}\nimpl<'a> TextProvider<&'a [u8]> for &'a [u8] {\n    type I = std::iter::Once<&'a [u8]>;\n}\npub struct QueryMatches<I> { p: std::marker::PhantomData<I> }\nimpl<'tree, T: TextProvider<I>, I: AsRef<[u8]>> Iterator for QueryMatches<I> {\n    type Item = u32;\n    fn next(&mut self) -> Option<u32> { None }\n}\n",
        )],
    )?;
    let output = support::command(BINARY, &root)
        .args(["show", "I", "--all", "-C"])
        .arg(&root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        !text.contains("uses p::I src/lib.rs:5") && !text.contains("uses p::I src/lib.rs:7"),
        "{text}"
    );
    assert!(
        text.contains("src/lib.rs:5-5 alias TextProvider::I"),
        "{text}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// Runs `show NAME --all` on a Rust fixture.
fn shown(root: &std::path::Path, name: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(BINARY, root)
        .args(["show", name, "--all", "-C"])
        .arg(root)
        .output()?;
    assert!(
        output.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

/// Source sites that `show NAME --all` lists, as `path:line`. A line without a path continues the
/// first path of the line before.
fn users(root: &std::path::Path, name: &str) -> Result<Vec<String>, Box<dyn Error>> {
    let mut path = String::new();
    let mut sites = Vec::new();
    for line in shown(root, name)?.lines() {
        for word in line.split(' ').filter(|word| !word.contains("::")) {
            if let Some((file, position)) = word.split_once(':') {
                if file.ends_with(".rs") {
                    file.clone_into(&mut path);
                }
                if line.starts_with("@ ") {
                    let line = position.split('+').next().unwrap_or_default();
                    sites.push(format!("{path}:{line}"));
                }
                break;
            } else if word.ends_with(".rs") {
                word.clone_into(&mut path);
            }
        }
    }
    Ok(sites)
}

#[test]
fn rust_types_are_used_by_bounds_macros_and_through_the_parent_module() -> Result<(), Box<dyn Error>>
{
    let root = rust_root(
        "rust-type-users",
        &[
            ("src/lib.rs", "pub mod model;\npub mod run;\n"),
            (
                "src/model.rs",
                r#"#[derive(Default)]
pub struct Config { pub deep: bool }
pub struct Dir;
pub struct Error;
pub trait Sink { type Error; fn put(&self); }
pub enum Mode { Fast { deep: bool }, Slow }
pub struct Span;
impl Span {
    pub fn end(&self) -> usize { 0 }
    pub fn stdout() -> Span { Span }
}
pub fn zero() -> u8 { 0 }
"#,
            ),
            (
                "src/run/mod.rs",
                r#"mod child;
use crate::model::{Config, Dir, Error, Mode, Sink, zero};
use regex::Regex;

pub struct Runner<S>(S);
impl<S: Sink> Runner<S> {
    pub fn first(&self) {}
    pub fn second(&self) {}
}
pub struct Plain;
impl Sink for Plain {
    type Error = Error;
    fn put(&self) {}
}
pub fn bounded<S: Sink>(sink: S) {}
pub fn failing() -> std::result::Result<u8, Error> { Ok(0) }
pub fn literals() { vec![Config { deep: true }]; }
pub fn defaults() { vec![Config::default()]; }
pub fn fast(mode: Mode) { if let Mode::Fast { deep } = mode {} }
suite!(named, |dir: Dir| { dir.run(); });
pub fn spans(re: &Regex) -> usize { re.find("x").map(|m| m.end()).unwrap_or(0) }
pub fn external() { termcolor::Span::stdout(); }
pub fn pick(kind: u8) -> fn() -> u8 { match kind { _ => zero } }
"#,
            ),
            (
                "src/run/child.rs",
                r#"use super::*;
pub fn nested(config: &Config) -> Mode { Mode::Slow }
"#,
            ),
        ],
    )?;
    for (name, expected) in [
        // `Config { .. }` and `Config::default()` in a macro; `use super::*` brings the import.
        (
            "Config",
            &[
                "src/run/mod.rs:17",
                "src/run/mod.rs:18",
                "src/run/child.rs:2",
            ][..],
        ),
        // A closure parameter in macro arguments.
        ("Dir", &["src/run/mod.rs:20"]),
        // Neither `trait Sink { type Error; }` nor the associated type next to the import.
        ("model::Error", &["src/run/mod.rs:12", "src/run/mod.rs:16"]),
        // A bound of the `impl` header once, not once per method.
        (
            "Sink",
            &["src/run/mod.rs:6", "src/run/mod.rs:15", "src/run/mod.rs:11"],
        ),
        // The parameter type and the head of the pattern `Mode::Fast { .. }`.
        (
            "Mode",
            &[
                "src/run/mod.rs:19",
                "src/run/mod.rs:19",
                "src/run/child.rs:2",
                "src/run/child.rs:2",
            ],
        ),
        // The value of a match arm.
        ("zero", &["src/run/mod.rs:23"]),
        // Members of external values: a closure parameter and a path outside the root.
        ("Span::end", &[]),
        ("Span::stdout", &[]),
    ] {
        assert_eq!(users(&root, name)?, expected, "{name}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
