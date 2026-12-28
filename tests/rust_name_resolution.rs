//! Rust macro invocations and function calls occupy separate source namespaces.

use crate::support;

use std::error::Error;
use std::fs;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

#[test]
fn question_marks_stop_at_the_nearest_rust_boundary() -> std::io::Result<()> {
    let source = r#"pub fn load(first: bool, input: Result<u8, u8>) -> Result<u8, u16> {
    if first {
        let n = input
            .map_err(u16::from)?;
        return Ok(n);
    }
    let convert = || -> Option<u8> { Some(input.ok()?) };
    let later = async { Ok::<u8, u8>(input?) };
    let text = "?";
    Ok(convert().ok_or(0u16)?)
}
fn nested(input: Option<Option<u8>>) -> Option<u8> {
    Some(input??)
}
fn convert(input: Result<u8, u8>) -> Result<u8, String> {
    let n = input
        .map(|n| n.saturating_mul(2))
        .map(|n| n.saturating_add(1))
        .map_err(|err| {
            let code = u16::from(err);
            code.to_string()
        })?;
    Ok(n)
}
fn check(code: u8) -> Result<(), u8> {
    let nested = || -> Result<(), u8> {
        match code {
            n if n > 1 => return Err(n),
            _ => Ok(()),
        }
    };
    if code == 0 { return Result::Err(9); }
    nested()
}"#;
    let root = rust_root("rust-propagation", &[("src/lib.rs", source)])?;
    let show = |line: u32, json: bool| -> std::io::Result<String> {
        let mut command = support::command(BINARY, &root);
        command
            .args(["show", &format!("src/lib.rs:{line}"), "--exact", "-C"])
            .arg(&root);
        if json {
            command.arg("--json");
        }
        let output = command.output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let mapped = show(4, false)?;
    assert!(
        mapped.contains(":3 input :4 .map_err(u16::from)? | if :2 first | fn :1"),
        "{mapped}"
    );
    let closure = show(7, true)?;
    assert!(
        closure.contains(":7 input.ok()? | closure :7") && !closure.contains("| fn :1"),
        "{closure}"
    );
    let future = show(8, false)?;
    assert!(
        future.contains(":8 input? | async :8") && !future.contains("| fn :1"),
        "{future}"
    );
    let err = show(28, false)?;
    assert!(
        err.contains("return :28 Err(n) | match :27 code :28 n if n > 1 | closure :26")
            && !err.contains("| fn :25"),
        "{err}"
    );
    let outer = show(32, true)?;
    assert!(
        outer.contains("return :32 Result::Err(9) | if :32 code == 0 | fn :25"),
        "{outer}"
    );
    for line in [3, 5, 9, 29, 33] {
        let plain = show(line, true)?;
        assert!(!plain.contains("\"t\":\"scope\""), "{plain}");
    }
    let nested = show(13, false)?;
    assert!(
        nested.matches("scope ").count() == 2
            && nested.contains(":13 input? | fn :12")
            && nested.contains(":13 input?? | fn :12"),
        "{nested}"
    );
    let chain = show(22, false)?;
    assert!(
        chain.contains(":16 input") && chain.contains(":21 code.to_string() :22 })? | fn :15"),
        "{chain}"
    );
    let changed = source
        .replace("if first", "if !first")
        .replace(".map_err(u16::from)", ".map_err(|_| 7u16)");
    fs::write(root.join("src/lib.rs"), changed)?;
    let replaced = show(4, true)?;
    assert!(
        replaced.contains(":4 .map_err(|_| 7u16)? | if :2 !first | fn :1")
            && !replaced.contains("u16::from"),
        "{replaced}"
    );
    fs::remove_dir_all(root)
}

#[test]
fn drop_sites_distinguish_outer_bindings_from_shadowing() -> std::io::Result<()> {
    let source = "pub fn run(pair: (String,String), ready: bool) {\n let (item, other) = pair;\n if ready {\n  let item = other;\n  drop(item);\n  println!(\"released\");\n }\n let consume = |item: String| { drop(item); };\n consume(String::new());\n std::mem::drop(item);\n}\n";
    let root = rust_root("rust-drop", &[("src/lib.rs", source)])?;
    let show = |line: u32| -> std::io::Result<String> {
        let output = support::command(BINARY, &root)
            .args(["show", &format!("src/lib.rs:{line}"), "--exact", "-C"])
            .arg(&root)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let inner = show(5)?;
    assert!(
        inner.contains("drop(item) | :4 let item = other; | if :3 ready | next :6 println!")
            && !inner.contains("| :2 let"),
        "{inner}"
    );
    let closure = show(8)?;
    assert!(
        closure.contains("drop(item) | let? | closure :8") && !closure.contains("| :2 let"),
        "{closure}"
    );
    let outer = show(10)?;
    assert!(
        outer.contains("std::mem::drop(item) | :2 let (item, other) = pair;")
            && !outer.contains("| :4 let"),
        "{outer}"
    );
    let changed = source
        .replace("let item = other;", "let r#item = other;")
        .replace("if ready", "if !ready");
    fs::write(root.join("src/lib.rs"), changed)?;
    let updated = show(5)?;
    assert!(
        updated.contains(":4 let r#item = other; | if :3 !ready"),
        "{updated}"
    );
    let condition =
        "fn check(item: String) {\n if { drop(item); true } { println!(\"done\"); }\n}\n";
    fs::write(root.join("src/lib.rs"), condition)?;
    let checked = show(2)?;
    assert!(
        checked.contains("drop(item) | let?") && !checked.contains("| if :2"),
        "{checked}"
    );
    let bypass = "fn close(handle: Option<String>) {\n let handle = match handle {\n  None => return,\n  Some(h) => h,\n };\n drop(handle);\n}\n";
    fs::write(root.join("src/lib.rs"), bypass)?;
    let exit = show(6)?;
    assert!(
        exit.contains("drop(handle) | :2 let handle = match handle {… :3 None => return,"),
        "{exit}"
    );
    fs::remove_dir_all(root)
}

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
    // The trait declares `I` at line 2, the `impl` at line 5; every other `I` is a parameter.
    for (place, alias) in [
        ("src/lib.rs:2", "src/lib.rs:2-2 alias TextProvider::I"),
        ("src/lib.rs:5", "src/lib.rs:5-5 alias TextProvider::I"),
    ] {
        assert!(shown(&root, place)?.contains(alias), "{place}");
        assert_eq!(users(&root, place)?, [""; 0], "{place}");
    }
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

/// Callees and used names (`> ` lines) that each function shows, and names it must not show.
type Expected<'a> = (&'a str, &'a [&'a str], &'a [&'a str]);

fn assert_outgoing(root: &std::path::Path, cases: &[Expected]) -> Result<(), Box<dyn Error>> {
    for (name, wanted, absent) in cases {
        let text = shown(root, name)?;
        let edges: Vec<&str> = text
            .lines()
            .filter(|line| line.starts_with("> ") || line.starts_with(">? "))
            .collect();
        let has = |target: &str| {
            edges
                .iter()
                .any(|edge| edge.split(' ').nth(1) == Some(target))
        };
        for target in *wanted {
            assert!(has(target), "{name} misses {target}: {text}");
        }
        for target in *absent {
            assert!(!has(target), "{name} must not reach {target}: {text}");
        }
    }
    Ok(())
}

#[test]
fn rust_traits_add_methods_to_types_of_other_crates() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-extension-traits",
        &[
            ("src/lib.rs", "pub mod ext;\npub mod run;\npub mod blind;\n"),
            (
                "src/ext.rs",
                r#"use http::{Request, Response, Uri};
pub struct Agent;
impl Agent { pub fn launch(&self) {} }
pub struct Body;
impl Body { pub fn read_all(&mut self) {} }
pub trait UriExt { fn ensure_valid(&self); fn len(&self) -> usize; }
impl UriExt for Uri { fn ensure_valid(&self) {} fn len(&self) -> usize { 0 } }
pub trait RequestExt<S> {
    fn with_default_agent(self) -> Agent where Self: Sized { self.with_agent() }
    fn with_agent(self) -> Agent;
}
impl<S> RequestExt<S> for Request<S> { fn with_agent(self) -> Agent { Agent } }
pub trait Matcher { fn find_at(&self); }
impl<M: Matcher> Matcher for &M { fn find_at(&self) { (*self).find_at() } }
pub fn call() -> Result<Response<Body>, ()> { Err(()) }
"#,
            ),
            (
                "src/run.rs",
                r#"use crate::ext::{call, RequestExt, UriExt};
use http::{Request, Uri};
pub fn declared(uri: &Uri) { uri.ensure_valid(); }
pub fn chained(url: &str) { Request::builder().uri(url).body(()).unwrap().with_agent().launch(); }
pub fn defaulted(url: &str) { Request::builder().uri(url).body(()).unwrap().with_default_agent().launch(); }
pub fn standard(names: Vec<String>) -> usize { names.len() }
pub fn body() { call().unwrap().body_mut().read_all(); }
pub fn direct() { call().unwrap().read_all(); }
pub fn bounded(regex: &pcre2::Regex) { use crate::ext::Matcher; regex.find_at(); }
"#,
            ),
            (
                "src/blind.rs",
                "use http::Uri;\npub fn unseen(uri: &Uri) { uri.ensure_valid(); }\n",
            ),
        ],
    )?;
    assert_outgoing(
        &root,
        &[
            ("declared", &["Uri::ensure_valid"], &[]),
            ("chained", &["Request::with_agent", "Agent::launch"], &[]),
            (
                "defaulted",
                &["RequestExt::with_default_agent", "Agent::launch"],
                &[],
            ),
            ("standard", &[], &["Uri::len", "UriExt::len"]),
            // The only project type behind a call on `Response<Body>`, never on the value itself.
            ("body", &["call", "Body::read_all"], &[]),
            ("direct", &["call"], &["Body::read_all"]),
            ("unseen", &[], &["Uri::ensure_valid"]),
            ("bounded", &[], &["M::find_at", "Matcher::find_at"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_impls_for_owning_pointers_answer_before_the_pointee() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-pointer-impls",
        &[(
            "src/lib.rs",
            r#"pub trait Transport { fn is_open(&mut self) -> bool; }
impl<T: Transport + ?Sized> Transport for Box<T> {
    fn is_open(&mut self) -> bool { (**self).is_open() }
}
pub struct Pool { transport: Box<dyn Transport> }
impl Pool { pub fn boxed(&mut self) -> bool { self.transport.is_open() } }
pub fn borrowed(transport: &mut dyn Transport) -> bool { transport.is_open() }
pub enum Either<A, B> { Left(A), Right(B) }
impl<A: Transport, B: Transport> Transport for Either<A, B> {
    fn is_open(&mut self) -> bool { match self { Either::Left(a) => a.is_open(), Either::Right(b) => b.is_open() } }
}
"#,
        )],
    )?;
    assert_outgoing(
        &root,
        &[
            ("boxed", &["Box::is_open"], &["Transport::is_open"]),
            ("borrowed", &["Transport::is_open"], &[]),
            ("Box::is_open", &["Transport::is_open"], &[]),
            ("Either::is_open", &["Transport::is_open"], &[]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_constants_variants_and_functions_are_used_wherever_an_expression_names_them()
-> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-value-positions",
        &[
            ("src/lib.rs", "pub mod model;\npub mod run;\n"),
            (
                "src/model.rs",
                "pub const LIMIT: usize = 3;\npub enum Color { Red, Green(u8), Blue }\npub fn digit() {}\npub fn space() {}\n",
            ),
            (
                "src/run.rs",
                r#"use crate::model::{digit, space, Color, LIMIT};
pub fn compared(n: usize) -> bool { n > LIMIT }
pub fn paired() -> (fn(), fn()) { (space, digit) }
pub fn listed() -> [fn(); 2] { [space, digit] }
pub fn shadowed(digit: u8) -> (u8, u8) { (digit, digit) }
pub fn globbed(color: Color) -> u8 {
    use Color::*;
    match color { Red => 0, Green(n) => n, Blue => 1 }
}
pub fn outside(limit: usize) -> Option<usize> { if limit > 1 { None } else { Some(limit) } }
"#,
            ),
        ],
    )?;
    assert_outgoing(
        &root,
        &[
            ("compared", &["LIMIT"], &[]),
            ("paired", &["space", "digit"], &[]),
            ("listed", &["space", "digit"], &[]),
            ("shadowed", &[], &["digit"]),
            (
                "globbed",
                &["Color", "Color::Red", "Color::Green", "Color::Blue"],
                &[],
            ),
            ("outside", &[], &["LIMIT", "Color"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_names_follow_private_imports_aliases_and_closed_modules() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-module-names",
        &[
            (
                "src/lib.rs",
                "pub mod error;\npub mod date;\nmod deep;\nuse deep::transport;\npub mod user;\npub mod load;\n",
            ),
            ("src/deep.rs", "pub mod transport;\n"),
            ("src/deep/transport.rs", "pub fn connect() {}\n"),
            (
                "src/error.rs",
                "pub struct Error;\npub type Result<T> = std::result::Result<T, Error>;\n",
            ),
            (
                "src/user.rs",
                "pub fn below() { crate::transport::connect(); }\n",
            ),
            (
                "src/load.rs",
                r#"use crate::error::Result;
pub struct Document;
impl Document {
    pub fn load() -> Result<Document> { Ok(Document) }
    pub fn pages(&self) -> usize { 0 }
}
pub fn spelled() -> std::result::Result<u8, ()> { Ok(1) }
pub fn aliased() -> Result<usize> { let doc = Document::load()?; Ok(doc.pages()) }
pub trait Render { fn render(&self) -> String; }
impl Render for str { fn render(&self) -> String { String::new() } }
"#,
            ),
            (
                "src/date.rs",
                r#"pub struct DateTime;
mod closed {
    use chrono::prelude::*;
    pub fn external(at: DateTime<Local>) {}
}
mod opened {
    use super::*;
    pub fn internal(at: DateTime) {}
}
"#,
            ),
        ],
    )?;
    assert_outgoing(
        &root,
        &[
            ("below", &["connect"], &[]),
            ("aliased", &["Document::load", "Document::pages"], &[]),
            ("external", &[], &["DateTime"]),
            ("internal", &["DateTime"], &[]),
        ],
    )?;
    assert_eq!(
        users(&root, "error::Result")?,
        // The alias uses `Error` on its own line; `std::result::Result` is no use of the alias.
        ["src/error.rs:2", "src/load.rs:4", "src/load.rs:8"]
    );
    assert!(!outgoing(&root, "spelled")?.contains("Result src/error.rs"));
    assert_eq!(users(&root, "Render")?, ["src/load.rs:10"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_macros_declare_the_methods_their_arguments_name() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-generated-methods",
        &[
            ("src/lib.rs", "pub mod object;\npub mod run;\n"),
            (
                "src/object.rs",
                r#"pub enum Object { Map(Map), Name(Name) }
pub struct Map;
pub struct Name;
impl Map { pub fn lookup(&self) {} }
impl Name { pub fn lookup(&self) {} }
macro_rules! getters {
    ($( $get:ident / $get_mut:ident : $variant:ident => $ret:ty; )+) => {
        $(
            pub fn $get(&self) -> Result<&$ret, ()> { Err(()) }
            pub fn $get_mut(&mut self) -> Result<&mut $ret, ()> { Err(()) }
        )+
    };
}
macro_rules! names {
    ($($name:ident),*) => { [$(stringify!($name)),*] };
}
impl Object {
    getters! {
        as_map / as_map_mut: Map => Map;
        as_name / as_name_mut: Name => Name;
    }
}
pub const NAMES: [&str; 1] = names!(as_list);
"#,
            ),
            (
                "src/run.rs",
                r#"use crate::object::Object;
pub fn map(object: &Object) { object.as_map().unwrap().lookup(); }
pub fn name(object: &mut Object) -> Result<(), ()> { object.as_name_mut()?.lookup(); Ok(()) }
pub fn list(object: &Object) { object.as_list(); }
"#,
            ),
        ],
    )?;
    assert_outgoing(
        &root,
        &[
            ("map", &["Object::as_map", "Map::lookup"], &["Name::lookup"]),
            (
                "name",
                &["Object::as_name_mut", "Name::lookup"],
                &["Map::lookup", "Object::as_name"],
            ),
            ("list", &[], &["Object::as_list", "as_list"]),
        ],
    )?;
    let card = shown(&root, "Object::as_map_mut")?;
    assert!(
        card.contains("src/object.rs:19-19")
            && card.contains("pub fn as_map_mut(&mut self) -> Result<&mut Map, ()>"),
        "{card}"
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_impls_of_one_type_are_told_apart_by_their_argument() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-impl-arguments",
        &[(
            "src/lib.rs",
            r#"pub struct Empty;
pub struct Full;
pub struct Builder<T>(T);
pub struct Left;
pub struct Right;
impl Builder<Empty> {
    pub fn make(left: Left) -> Left { left }
}
impl Builder<Full> {
    pub fn make(right: Right) -> Right { right }
}
pub fn empty() { Builder::<Empty>::make(Left); }
pub fn full() { Builder::<Full>::make(Right); }
pub fn other() { Builder::<Left>::make(Left); }
pub struct Single<T>(T);
impl<T> Single<T> { pub fn only() {} }
pub fn single() { crate::Single::<Vec<Left>>::only(); }
"#,
        )],
    )?;
    let line = |name: &str| -> Result<String, Box<dyn Error>> { shown(&root, name) };
    let (empty, full, other) = (line("empty")?, line("full")?, line("other")?);
    let exact = |text: &str, at: &str| {
        text.lines()
            .any(|l| l.starts_with("> Builder::make") && l.contains(at) && !l.contains('?'))
    };
    assert!(exact(&empty, ":7") && !exact(&empty, ":10"), "{empty}");
    assert!(exact(&full, ":10") && !exact(&full, ":7"), "{full}");
    let single = line("single")?;
    assert!(single.contains("> Single::only"), "{single}");
    assert!(!exact(&other, ":7") && !exact(&other, ":10"), "{other}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_impl_arguments_reach_callers_of_other_files_after_an_edit() -> Result<(), Box<dyn Error>> {
    let header = |first: &str, second: &str| {
        format!(
            "pub struct Empty;\npub struct Full;\npub struct Builder<T>(T);
impl Builder<{first}> {{\n    pub fn make() {{}}\n}}
impl Builder<{second}> {{\n    pub fn make() {{}}\n}}\n"
        )
    };
    let root = rust_root(
        "rust-impl-arguments-edit",
        &[
            ("src/lib.rs", "pub mod build;\npub mod user;\n"),
            ("src/build.rs", &header("Empty", "Full")),
            (
                "src/user.rs",
                "use crate::build::{Builder, Empty};\npub fn empty() { Builder::<Empty>::make(); }\n",
            ),
        ],
    )?;
    let called = |shown: &str, line: &str| {
        shown
            .lines()
            .any(|l| l == format!("> Builder::make src/build.rs:{line}"))
    };
    let before = shown(&root, "empty")?;
    assert!(called(&before, "5"), "{before}");
    std::fs::write(root.join("src/build.rs"), header("Full", "Empty"))?;
    let after = shown(&root, "empty")?;
    assert!(called(&after, "8"), "{after}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_locks_and_weak_pointers_lead_to_the_value_inside() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-locks",
        &[(
            "src/lib.rs",
            r#"use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock, Weak};
pub struct Pool;
pub struct Entry;
impl Pool { pub fn add(&self) {} pub fn read(&self) {} }
impl Entry { pub fn add(&self) {} }
pub struct Owner {
    pool: Arc<Mutex<Pool>>,
    weak: Weak<Mutex<Pool>>,
    entries: RwLock<HashMap<String, Entry>>,
}
impl Owner {
    pub fn standard(&self) { self.pool.lock().unwrap().add(); }
    pub fn direct(&self) { self.pool.lock().add(); }
    pub fn upgraded(&self) { let Some(arc) = self.weak.upgrade() else { return }; let pool = arc.lock().unwrap(); pool.add(); }
    pub fn nested(&self) { self.entries.read().unwrap().get("a").unwrap().add(); }
}
"#,
        )],
    )?;
    let pool: &[&str] = &["Pool::add"];
    let entry: &[&str] = &["Entry::add"];
    assert_outgoing(
        &root,
        &[
            ("standard", pool, entry),
            ("direct", pool, entry),
            ("upgraded", pool, entry),
            ("nested", entry, &["Pool::add", "Pool::read"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_types_of_inline_modules_keep_their_members_behind_a_reexport() -> Result<(), Box<dyn Error>>
{
    let root = rust_root(
        "rust-inline-reexport",
        &[
            (
                "src/lib.rs",
                "pub mod write;\npub mod user;\npub use crate::write::Writer;\n",
            ),
            (
                "src/write.rs",
                "pub(crate) mod inner { pub struct Writer(u8); }
pub use inner::Writer;
impl Writer {
    pub fn new() -> Writer { todo!() }
    pub fn finish(self) {}
}
pub struct Reader;
impl Reader { pub fn finish(self) {} }
",
            ),
            (
                "src/user.rs",
                "pub fn root() { use crate::Writer; let writer = Writer::new(); writer.finish(); }
pub fn direct() { let writer = crate::write::Writer::new(); writer.finish(); }
",
            ),
        ],
    )?;
    let expected: &[&str] = &["Writer::new", "Writer::finish"];
    let wrong: &[&str] = &["Reader::finish"];
    assert_outgoing(
        &root,
        &[("root", expected, wrong), ("direct", expected, wrong)],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_receivers_follow_result_aliases_variants_and_unsafe_blocks() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-receivers",
        &[(
            "src/lib.rs",
            "pub type Outcome<T> = Result<T, ()>;
pub type Pair<T> = (T, Archive);
pub enum Flag { Left }
impl Flag { pub const FIRST: Self = Flag::Left; pub fn bits(&self) {} pub fn own() { Self::FIRST.bits(); } }
pub enum Mode { Left }
impl Mode { pub fn bits(&self) {} }
pub struct Archive;
impl Archive {
    pub fn open() -> Outcome<Archive> { todo!() }
    pub fn pair() -> Pair<Archive> { todo!() }
    pub fn len(&self) {}
}
pub struct Other;
impl Other { pub fn len(&self) {} }
pub struct Settings { level: u8, name: u8 }
impl Default for Settings { fn default() -> Self { todo!() } }
impl Default for Other { fn default() -> Self { todo!() } }
pub fn aliased() { let archive = Archive::open().unwrap(); archive.len(); }
pub fn paired() { let archive = Archive::pair().unwrap(); archive.len(); }
pub fn variant() { Flag::Left.bits(); }
pub fn constant() { crate::Flag::FIRST.bits(); }
pub fn guarded() { let archive = unsafe { Archive::open().unwrap() }; archive.len(); }
pub fn updated() -> Settings { Settings { level: 3, ..Default::default() } }
",
        )],
    )?;
    let archive: &[&str] = &["Archive::len"];
    let other: &[&str] = &["Other::len"];
    assert_outgoing(
        &root,
        &[
            ("aliased", archive, other),
            (
                "paired",
                &["Archive::pair"],
                &["Archive::len", "Other::len"],
            ),
            ("variant", &["Flag::bits"], &["Mode::bits"]),
            ("constant", &["Flag::bits"], &["Mode::bits"]),
            ("own", &["Flag::bits"], &["Mode::bits"]),
            ("guarded", archive, other),
            ("updated", &["Settings::default"], &["Other::default"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_associated_types_are_used_through_their_trait() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-associated-types",
        &[
            ("src/lib.rs", "pub mod sink;\npub mod run;\n"),
            (
                "src/sink.rs",
                r#"pub trait Sink {
    type Failure;
    fn matched(&self) -> Result<bool, Self::Failure>;
}
pub trait Other {
    type Failure;
}
pub struct Core;
impl Sink for Core {
    type Failure = u8;
    fn matched(&self) -> Result<bool, Self::Failure> { Ok(true) }
}
"#,
            ),
            (
                "src/run.rs",
                r#"use crate::sink::{Other, Sink};
pub fn bound<S: Sink>(sink: &S) -> Result<bool, S::Failure> { sink.matched() }
pub fn clause<S>(sink: &S) -> Result<bool, S::Failure>
where
    S: Sink,
{
    sink.matched()
}
pub struct Twin<S>(S);
impl<S: Sink> Twin<S> {
    pub fn outer(&self) -> Option<S::Failure> { None }
}
pub fn cast<S: Sink + Other>(_: &S) -> Option<<S as Other>::Failure> { None }
pub fn unclear<S: Sink + Other>(_: &S) -> Option<S::Failure> { None }
pub fn foreign<S: Iterator>(_: &S) -> Option<S::Failure> { None }
"#,
            ),
        ],
    )?;
    let sink = users(&root, "src/sink.rs:2")?;
    assert_eq!(
        sink,
        [
            "src/sink.rs:3",
            "src/run.rs:2",
            "src/run.rs:3",
            "src/run.rs:11"
        ]
    );
    let other = users(&root, "src/sink.rs:6")?;
    assert_eq!(other, ["src/run.rs:13"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_variants_are_found_in_methods_macros_and_struct_literals() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-variant-places",
        &[(
            "src/lib.rs",
            r#"pub enum Token { Any, Class { wide: bool } }
pub struct Reader;
impl Reader {
    pub fn read(&self) -> u8 {
        enum Phase { Start, Stop }
        let mut phase = Phase::Start;
        if self.done() { phase = Phase::Stop; }
        match phase { Phase::Start => 0, Phase::Stop => 1 }
    }
    fn done(&self) -> bool { true }
}
pub mod shapes {
    use super::Token::{self, *};
    pub fn class() -> Token { Class { wide: true } }
    pub fn list() -> Vec<Token> {
        vec![Any]
    }
}
pub fn closed() -> usize { stringify!(Any).len() }
"#,
        )],
    )?;
    assert_eq!(users(&root, "Start")?, ["src/lib.rs:6", "src/lib.rs:8"]);
    assert_eq!(users(&root, "Class")?, ["src/lib.rs:14"]);
    assert_eq!(users(&root, "Any")?, ["src/lib.rs:16"]);
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_generic_functions_passed_as_values_are_not_dead() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-generic-values",
        &[(
            "src/lib.rs",
            r#"pub struct Hooks { decode: Option<fn()>, last: fn() }
pub fn hooks<D>() -> Hooks {
    fn nested<D>() {}
    Hooks { decode: Some(nested::<D>), last: outer::<D> }
}
fn outer<D>() {}
fn unused<D>() {}
#[unsafe(no_mangle)]
extern "C" fn linked() {}
"#,
        )],
    )?;
    assert_eq!(users(&root, "nested")?, ["src/lib.rs:4"]);
    assert_eq!(users(&root, "outer")?, ["src/lib.rs:4"]);
    let output = support::command(BINARY, &root)
        .args(["audit", "-C"])
        .arg(&root)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    let dead = text
        .split("dead\n")
        .nth(1)
        .and_then(|rest| rest.split("unused\n").next())
        .unwrap_or_default();
    assert_eq!(dead, "p::unused src/lib.rs:7\n", "{text}");
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_callbacks_give_the_next_step_its_type() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-callbacks",
        &[(
            "src/lib.rs",
            "pub struct Table;
impl Table {
    pub fn find(&self, key: &[u8]) -> Result<&Node, ()> { todo!() }
    pub fn seal(&self) {}
}
pub struct Node;
impl Node {
    pub fn table(&self) -> Result<&Table, ()> { todo!() }
    pub fn seal(&self) {}
    pub fn size(&self) -> usize { 0 }
}
pub fn open() -> Option<Node> { todo!() }
pub fn all() -> Vec<Node> { todo!() }
pub fn path() { let table = open().ok_or(()).and_then(Node::table).unwrap(); table.seal(); }
pub fn closure(table: &Table) {
    if let Some(inner) = table.find(b\"a,)\").and_then(|node| node.table()).ok() { inner.seal(); }
}
pub fn listed() { for table in all().iter().filter_map(|node| node.table().ok()) { table.seal(); } }
pub fn mapped() { all().iter().map(Node::table).next().unwrap().unwrap().seal(); }
pub fn long(table: &Table) {
    table.find(b\"a key that is long enough\").and_then(Node::table).and_then(|table| table.find(b\"other\")).unwrap().seal();
}
pub fn fallback(table: Option<Node>) { table.map_or(Err(()), |node| node.table()).unwrap().seal(); }
pub fn unknown() { open().map(|node| { node.size() }).unwrap().seal(); }
pub fn number() { open().map(|node| node.size() + 1).unwrap().seal(); }
",
        )],
    )?;
    let table: &[&str] = &["Table::seal"];
    let node: &[&str] = &["Node::seal"];
    assert_outgoing(
        &root,
        &[
            ("path", table, node),
            ("closure", table, node),
            ("listed", table, node),
            ("mapped", table, node),
            ("long", node, table),
            ("fallback", table, node),
            ("unknown", &["open"], &["Table::seal", "Node::seal"]),
            ("number", &["open"], &["Table::seal", "Node::seal"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_branches_give_a_variable_its_type() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-branches",
        &[(
            "src/lib.rs",
            "pub struct Table;
impl Table { pub fn seal(&self) {} pub fn node(&self) -> Node { todo!() } }
pub struct Node;
impl Node { pub fn seal(&self) {} pub fn table(&self) -> Result<Table, ()> { todo!() } }
pub fn matched(node: &Node) {
    let table = match node.table() { Ok(table) => table, Err(_) => return };
    table.seal();
}
pub fn second(node: &Node, plain: bool) {
    let inner = if plain { return } else { node.table().unwrap() };
    inner.seal();
}
pub fn renamed(node: &Node) {
    let value = match node.table() { Err(_) => return, Ok(node) => node.node() };
    value.seal();
}
pub fn bound(value: &Table) {
    let found = match value.node() { value => value.seal() };
    found.seal();
}
pub fn wrapped(node: &Node, plain: bool) {
    let found = if plain { Some(node) } else { None };
    found.seal();
}
pub fn place(node: *const Node) { unsafe { (*node).table().unwrap().seal(); } }
",
        )],
    )?;
    let table: &[&str] = &["Table::seal"];
    let node: &[&str] = &["Node::seal"];
    assert_outgoing(
        &root,
        &[
            ("matched", table, node),
            ("second", table, node),
            ("renamed", node, table),
            ("bound", &["Table::node", "Node::seal"], &["Table::seal"]),
            ("wrapped", &[], &["Table::seal", "Node::seal"]),
            ("place", table, node),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_traits_for_every_bounded_type_reach_foreign_and_generic_values()
-> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-blanket",
        &[
            (
                "src/lib.rs",
                "pub mod ext;\npub mod user;\npub mod other;\n",
            ),
            (
                "src/ext.rs",
                "use std::io::Read;
pub trait ReadExt: Read { fn read_word(&mut self) -> u16 { 0 } }
impl<R: Read> ReadExt for R {}
pub trait OwnExt { fn read_page(&mut self) -> u16 { 0 } }
pub struct Local;
impl OwnExt for Local {}
",
            ),
            (
                "src/user.rs",
                "use crate::ext::{OwnExt, ReadExt};
use std::io::Read;
pub fn generic<R: Read>(reader: &mut R) { reader.read_word(); }
pub fn foreign(mut file: std::fs::File) { file.read_word(); }
pub fn own<R: Read>(reader: &mut R) { reader.read_page(); }
",
            ),
            (
                "src/other.rs",
                "pub trait Host { type R; }
impl Host for u8 { type R = u8; }
pub fn hidden(mut file: std::fs::File) { file.read_word(); }
",
            ),
        ],
    )?;
    let word: &[&str] = &["ReadExt::read_word"];
    assert_outgoing(
        &root,
        &[
            ("generic", word, &[]),
            ("foreign", word, &[]),
            ("own", &[], &["OwnExt::read_page"]),
            ("hidden", &[], word),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_indexed_collections_and_raw_pointers_lead_to_their_values() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-indexed",
        &[(
            "src/lib.rs",
            "use indexmap::IndexMap;
use std::ptr::NonNull;
pub struct Name;
impl Name { pub fn seal(&self) {} }
pub struct Entry;
impl Entry { pub fn seal(&self) {} }
pub struct Files { files: IndexMap<Name, Entry>, last: NonNull<Entry> }
impl Files {
    pub fn values(&self) { for file in self.files.values() { file.seal(); } }
    pub fn placed(&self) { let (_, file) = self.files.get_index(0).unwrap(); file.seal(); }
    pub fn numbered(&self) { let file = &self.files[0]; file.seal(); }
    pub fn pointed(&mut self) { unsafe { self.last.as_mut().seal(); } }
    pub fn keys(&self) { for name in self.files.keys() { name.seal(); } }
}
",
        )],
    )?;
    let entry: &[&str] = &["Entry::seal"];
    let name: &[&str] = &["Name::seal"];
    assert_outgoing(
        &root,
        &[
            ("values", entry, name),
            ("placed", entry, name),
            ("numbered", entry, name),
            ("pointed", entry, name),
            ("keys", name, entry),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_bounds_of_a_type_and_its_impl_type_the_generic_fields() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-type-bounds",
        &[(
            "src/lib.rs",
            "pub mod sealed { pub trait Extra { fn seal(&self) {} } }
pub trait Plain { fn seal(&self) {} }
pub struct Options<'a, T: sealed::Extra> { extra: T, name: &'a str }
pub struct Clause<T> where T: Plain { plain: T }
pub struct Finder<Direction> { direction: Direction }
pub struct Pair<A, B> { first: A, second: B }
pub fn declared<T: sealed::Extra>(options: Options<'_, T>) { options.extra.seal(); }
pub fn clause<T: Plain>(options: Clause<T>) { options.plain.seal(); }
impl<T: Plain> Finder<T> { pub fn found(&self) { self.direction.seal(); } }
impl<A: Plain, B: sealed::Extra> Pair<A, B> { pub fn either(&self) { self.first.seal(); } }
",
        )],
    )?;
    let extra: &[&str] = &["sealed::Extra::seal"];
    let plain: &[&str] = &["Plain::seal"];
    assert_outgoing(
        &root,
        &[
            ("declared", extra, plain),
            ("clause", plain, extra),
            ("found", plain, extra),
            ("either", &[], extra),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_results_a_call_names_lead_to_their_type() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-named-results",
        &[(
            "src/lib.rs",
            "use std::sync::{mpsc::Receiver, LazyLock, OnceLock};
pub struct Limit;
impl Limit { pub fn seal(&self) {} }
pub struct Other;
impl Other { pub fn seal(&self) {} }
pub struct Level(pub Limit);
static LIMIT: LazyLock<Limit> = LazyLock::new(|| Limit);
pub fn extension(request: http::Request<()>) {
    let level = request.extensions().get::<Level>().cloned().unwrap();
    level.0.seal();
}
pub fn parsed(text: &str) { text.parse::<Limit>().unwrap().seal(); }
pub fn collected(request: http::Request<()>) {
    for limit in request.names().collect::<Vec<Limit>>() { limit.seal(); }
}
pub fn keyed(limits: http::Limits) { limits.get::<Limit>(1).unwrap().seal(); }
pub fn valued(limits: std::collections::HashMap<Other, Limit>, key: Other) {
    limits.get::<Other>(&key).unwrap().seal();
}
pub fn unnamed(text: &str) { text.parse::<_>().unwrap().seal(); }
pub fn unrelated(text: http::Text) { text.convert::<Limit>().seal(); }
pub fn once(cell: OnceLock<Limit>) { cell.get().unwrap().seal(); }
pub fn received(limits: Receiver<Limit>) { limits.recv().unwrap().seal(); }
pub fn lazy() { LIMIT.seal(); }
",
        )],
    )?;
    let limit: &[&str] = &["Limit::seal"];
    let other: &[&str] = &["Other::seal"];
    assert_outgoing(
        &root,
        &[
            ("extension", limit, other),
            ("parsed", limit, other),
            ("collected", limit, other),
            ("keyed", &[], limit),
            ("valued", limit, other),
            ("unnamed", &[], limit),
            ("unrelated", &[], limit),
            ("once", limit, other),
            ("received", limit, other),
            ("lazy", limit, other),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_impl_blocks_for_one_argument_give_its_result() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-applied",
        &[(
            "src/lib.rs",
            "pub struct Open;
pub struct Ready;
pub struct Config;
impl Config { pub fn seal(&self) {} }
pub struct Request;
impl Request { pub fn seal(&self) {} }
pub struct Builder<S>(S);
impl<S> Builder<S> { pub fn set(self) -> Self { self } }
impl Builder<Open> { pub fn build(self) -> Config { Config } }
impl Builder<Ready> { pub fn build(self) -> Request { Request } }
pub fn start() -> Builder<Open> { Builder(Open) }
pub fn finish() -> Builder<Ready> { Builder(Ready) }
pub fn opened() { start().set().build().seal(); }
pub fn readied() { let request = finish().set().build(); request.seal(); }
pub fn unknown<S>(builder: Builder<S>) { builder.build().seal(); }
",
        )],
    )?;
    let config: &[&str] = &["Config::seal"];
    let request: &[&str] = &["Request::seal"];
    assert_outgoing(
        &root,
        &[
            ("opened", config, request),
            ("readied", request, config),
            ("unknown", &[], config),
            ("unknown", &[], request),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_foreign_collections_hand_over_the_project_type_they_name() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-foreign-collection",
        &[(
            "src/lib.rs",
            "use hashbrown::HashTable;
use std::ptr::NonNull;
pub struct Node;
impl Node { pub fn seal(&self) -> u8 { 0 } }
pub struct Other;
impl Other { pub fn seal(&self) -> u8 { 0 } }
pub struct Lone;
impl Lone { pub fn key_ref(&self) -> u8 { 0 } }
pub struct Tables { nodes: HashTable<NonNull<Node>>, bytes: HashTable<u8> }
impl Tables {
    pub fn named(&self) { self.nodes.find(1, |node| (*node).as_ref().seal() == 1); }
    pub fn bytes(&self) { self.bytes.find(1, |byte| (*byte).as_ref().key_ref() == 1); }
}
",
        )],
    )?;
    assert_outgoing(
        &root,
        &[
            ("named", &["Node::seal"], &["Other::seal"]),
            ("bytes", &[], &["Lone::key_ref"]),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_operators_call_the_method_of_a_known_operand() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-operators",
        &[(
            "src/lib.rs",
            "use std::ops::{Add, BitOrAssign, Index};
#[derive(Clone, Copy)]
pub struct Moment;
pub struct Span;
impl Add<Span> for Moment { type Output = Moment; fn add(self, span: Span) -> Moment { self } }
pub struct Flags;
impl BitOrAssign<u16> for Flags { fn bitor_assign(&mut self, bits: u16) {} }
pub struct Header { flags: Flags, size: u16 }
pub struct Table;
impl Index<u8> for Table { type Output = u8; fn index(&self, at: u8) -> &u8 { &0 } }
pub fn later(start: Moment, span: Span) -> Moment { start + span }
pub fn borrowed(start: &Moment, span: Span) { let end = &start + span; }
pub fn marked(header: &mut Header, bits: u16) { header.flags |= bits; }
pub fn placed(table: &Table, at: u8) -> u8 { table[at] }
pub fn numbers(first: u16, second: u16) -> u16 { first + second }
pub fn sized(header: &mut Header, bits: u16) { header.size |= bits; }
pub fn listed(items: Vec<u8>, at: usize) -> u8 { items[at] }
pub fn unknown(start: chrono::Moment, span: Span) { let end = start + span; }
pub fn reversed(start: u8, moment: Moment) { let end = start + moment; }
",
        )],
    )?;
    let add: &[&str] = &["Moment::add"];
    let or: &[&str] = &["Flags::bitor_assign"];
    let index: &[&str] = &["Table::index"];
    assert_outgoing(
        &root,
        &[
            ("later", add, &[]),
            ("borrowed", add, &[]),
            ("marked", or, &[]),
            ("placed", index, &[]),
            ("numbers", &[], add),
            ("sized", &[], or),
            ("listed", &[], index),
            ("unknown", &[], add),
            ("reversed", &[], add),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_tuple_patterns_take_the_values_of_a_tuple_apart() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-tuple-values",
        &[(
            "src/lib.rs",
            "pub struct Call;
impl Call { pub fn seal(&self) {} }
pub struct Link;
impl Link { pub fn seal(&self) {} }
pub struct Run { call: Option<Call>, link: Option<Link> }
impl Run {
    pub fn first(&mut self) {
        let (Some(call), Some(_)) = (&mut self.call, &mut self.link) else { return };
        call.seal();
    }
    pub fn second(&mut self) {
        if let (Some(_), Some(link)) = (&self.call, &self.link) { link.seal(); }
    }
    pub fn arm(&self, call: Call, link: Link) {
        match (call, link) { (_, other) => other.seal() }
    }
    pub fn made(&self) { let (_, value) = (self.call)(1, 2); value.seal(); }
}
",
        )],
    )?;
    let call: &[&str] = &["Call::seal"];
    let link: &[&str] = &["Link::seal"];
    assert_outgoing(
        &root,
        &[
            ("Run::first", call, link),
            ("Run::second", link, call),
            ("Run::arm", link, call),
            ("Run::made", &[], link),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rust_associated_types_and_index_blocks_give_the_type_they_name() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-associated-types",
        &[(
            "src/lib.rs",
            "use std::ops::Index;
pub struct Node;
impl Node { pub fn text(&self) {} }
pub struct Walk;
impl Walk { pub fn rewind(&self) {} pub fn text(&self) {} }
impl Iterator for Walk { type Item = Node; fn next(&mut self) -> Option<Node> { None } }
pub struct Tree;
impl IntoIterator for Tree {
    type Item = Node;
    type IntoIter = Walk;
    fn into_iter(self) -> Self::IntoIter { Walk }
}
impl Index<usize> for Tree { type Output = Node; fn index(&self, at: usize) -> &Self::Output { loop {} } }
pub struct Pair;
impl Index<usize> for Pair { type Output = Node; fn index(&self, at: usize) -> &Node { loop {} } }
impl Index<char> for Pair { type Output = Walk; fn index(&self, at: char) -> &Walk { loop {} } }
pub fn walk(tree: Tree) { let walk = tree.into_iter(); walk.rewind(); }
pub fn step(tree: Tree) { let mut walk = tree.into_iter(); assert!(walk.next().unwrap().text() == ()); }
pub fn pick(tree: &Tree) { tree[0].text(); }
pub fn either(pair: &Pair) { pair[0].text(); }
pub struct Page<T: AsRef<[Node]> = Vec<Node>> { cells: T }
impl<T: AsRef<[Node]>> Page<T> { pub fn own(&self) { self.cells[0].text(); } }
pub fn page(page: &Page) { page.cells[0].text(); }
pub struct Rows { rows: Vec<Vec<Node>> }
impl Rows {
    pub fn cell(&self, at: usize) { self.rows[at][self.rows[..at].len()].text(); }
    pub fn slice(&self, walks: &[Walk]) { walks[1..][0].text(); }
}
",
        )],
    )?;
    let node: &[&str] = &["Node::text"];
    let walk: &[&str] = &["Walk::text"];
    assert_outgoing(
        &root,
        &[
            ("walk", &["Walk::rewind"], &[]),
            ("step", node, walk),
            ("pick", node, walk),
            ("either", &[], &["Node::text", "Walk::text"]),
            ("page", node, walk),
            ("Page::own", &[], &["Node::text", "Walk::text"]),
            ("Rows::cell", node, walk),
            ("Rows::slice", walk, node),
        ],
    )?;
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `pub use inner::run;` is the only trace of the file that hands a function on; a private `use`
/// that nothing follows, a module and a function of the same name elsewhere are none.
#[test]
fn a_reexported_function_is_used_by_its_file() -> Result<(), Box<dyn Error>> {
    let root = rust_root(
        "rust-reexported-functions",
        &[
            (
                "src/lib.rs",
                "mod inner;\nmod other;\npub use crate::inner::{deep, make as build};\npub(crate) use other::run;\npub use other::twice;\npub fn both() -> u8 { twice() }\n",
            ),
            (
                "src/inner/mod.rs",
                "pub mod deep;\npub fn make() -> u8 { 1 }\npub fn free() -> u8 { 1 }\n",
            ),
            ("src/inner/deep.rs", "pub fn low() {}\n"),
            (
                "src/other.rs",
                "use crate::inner::free;\npub fn run() -> u8 { 1 }\npub fn twice() -> u8 { 2 }\npub fn make() -> u8 { 3 }\n",
            ),
        ],
    )?;
    assert_eq!(users(&root, "src/inner/mod.rs::make")?, ["src/lib.rs:3"]);
    assert_eq!(users(&root, "run")?, ["src/lib.rs:4"]);
    // The call says more than the `use` line of its file.
    assert_eq!(users(&root, "twice")?, ["src/lib.rs:6"]);
    assert_eq!(users(&root, "src/other.rs::make")?, [""; 0]);
    assert_eq!(users(&root, "free")?, [""; 0]);
    fs::remove_dir_all(root)?;
    Ok(())
}
