//! A comment behind code belongs to that code. Read as the documentation of the next declaration
//! it would describe the wrong one.

use std::error::Error;
use std::fs;

use super::support;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

#[test]
fn a_comment_behind_code_does_not_document_the_next_declaration() -> TestResult {
    let root = support::exclusive_dir("trailing-comments")?;
    let files = [
        (
            "a.ts",
            "const one = 1; // OLD\nexport function two() {}\n// NEW\nexport function three() {}\n",
        ),
        (
            "a.tsx",
            "const one = 1; // OLD\nexport function two() {}\n// NEW\nexport function three() {}\n",
        ),
        (
            "a.js",
            "const one = 1; // OLD\nfunction two() {}\n// NEW\nfunction three() {}\n",
        ),
        (
            "a.go",
            "package a\n\nconst one = 1 // OLD\nfunc two() {}\n// NEW\nfunc three() {}\n",
        ),
        (
            "a.rs",
            "const ONE: u8 = 1; // OLD\nfn two() {}\n// NEW\nfn three() {}\n",
        ),
        (
            "A.java",
            "class A {\n  int one = 1; // OLD\n  void two() {}\n  // NEW\n  void three() {}\n}\n",
        ),
        (
            "A.kt",
            "class A {\n  val one = 1 // OLD\n  fun two() {}\n  // NEW\n  fun three() {}\n}\n",
        ),
        (
            "A.cs",
            "class A {\n  int One = 1; // OLD\n  void two() {}\n  // NEW\n  void three() {}\n}\n",
        ),
        (
            "A.php",
            "<?php\nclass A {\n  public $one = 1; // OLD\n  function two() {}\n  # NEW\n  function three() {}\n}\n",
        ),
        (
            "A.swift",
            "class A {\n  let one = 1 // OLD\n  func two() {}\n  // NEW\n  func three() {}\n}\n",
        ),
        (
            "a.rb",
            "ONE = 1 # OLD\ndef two\nend\n# NEW\ndef three\nend\n",
        ),
        (
            "A.scala",
            "object A {\n  val one = 1 // OLD\n  def two() = 1\n  // NEW\n  def three() = 1\n}\n",
        ),
        (
            "a.dart",
            "class A {\n  int one = 1; // OLD\n  void two() {}\n  // NEW\n  void three() {}\n}\n",
        ),
        (
            "a.lua",
            "local one = 1 -- OLD\nfunction two() end\n-- NEW\nfunction three() end\n",
        ),
        (
            "a.zig",
            "const one = 1; // OLD\nfn two() void {}\n// NEW\nfn three() void {}\n",
        ),
        (
            "a.sh",
            "one=1 # OLD\ntwo() { echo; }\n# NEW\nthree() { echo; }\n",
        ),
        (
            "a.c",
            "int one = 1; // OLD\nint two(void) { return 1; }\n// NEW\nint three(void) { return 1; }\n",
        ),
        (
            "a.py",
            "one = 1 # OLD\ndef two(): pass\n# NEW\ndef three(): pass\n",
        ),
        (
            "a.sol",
            "contract A {\n  uint one = 1; // OLD\n  function two() public {}\n  // NEW\n  function three() public {}\n}\n",
        ),
        (
            "a.ex",
            "defmodule A do\n  @one 1 # OLD\n  def two(), do: 1\n  # NEW\n  def three(), do: 1\nend\n",
        ),
        (
            "a.jl",
            "one = 1 # OLD\nfunction two() end\n# NEW\nfunction three() end\n",
        ),
        (
            "a.R",
            "one <- 1 # OLD\ntwo <- function() 1\n# NEW\nthree <- function() 1\n",
        ),
        (
            "a.ml",
            "let one = 1 (* OLD *)\nlet two () = 1\n(* NEW *)\nlet three () = 1\n",
        ),
    ];
    for (file, source) in files {
        fs::write(root.join(file), source)?;
    }
    let card = |name: String| -> Result<String, Box<dyn Error>> {
        let output = support::command(BINARY, &root)
            .args(["show", &name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    for (file, _) in files {
        let two = card(format!("{file}::two"))?;
        assert!(two.contains("two") && !two.contains("OLD"), "{file}: {two}");
        // A comment on a line of its own still does.
        let three = card(format!("{file}::three"))?;
        assert!(three.contains("NEW"), "{file}: {three}");
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
