//! A field is no symbol of the index, yet `show Type.field` names its declaration, who writes it and
//! who reads it, and leaves out locals, parameters and fields of the same name in other types.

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

#[test]
fn a_field_names_its_writers_and_readers() -> TestResult {
    let root = support::exclusive_dir("fields")?;
    for (file, source, field, expected) in [
        (
            "a.go",
            "package a\n\ntype Row struct {\n\tsize int\n}\n\ntype Other struct {\n\tsize int\n}\n\nfunc make() *Row {\n\treturn &Row{size: 1}\n}\n\nfunc (r *Row) grow() {\n\tr.size += 1\n}\n\nfunc read(rows []*Row, o Other) int {\n\tsize := o.size\n\tfor _, row := range rows {\n\t\tsize = row.size\n\t}\n\treturn size\n}\n",
            "Row.size",
            &[
                "a.go:4 field Row.size",
                "size int",
                "w make a.go:12",
                "rw Row.grow :16",
                "r read :22",
            ][..],
        ),
        (
            "A.java",
            "class Row {\n  int size;\n  Row(int size) { this.size = size; }\n  int length() { return size; }\n  void set(int size) { size = 2; }\n}\nclass Use {\n  int size;\n  int get(Row row) { return row.size + size; }\n}\n",
            "Row.size",
            &[
                "A.java:2 field Row.size",
                "int size;",
                "w Row.Row A.java:3",
                "r Row.length :4",
                "r Use.get :9",
            ],
        ),
        (
            "a.py",
            "class Row:\n    def __init__(self):\n        self.size = 1\n    def grow(self, size):\n        self.size += size\n\ndef read(row: Row):\n    size = 3\n    return row.size\n",
            "Row.size",
            &[
                "a.py:3 field Row.size",
                "self.size = 1",
                "w Row.__init__ a.py:3",
                "rw Row.grow :5",
                "r read :9",
            ],
        ),
        (
            "a.ts",
            "class Row {\n  constructor(private size: number) {}\n  grow() { this.size++; }\n  read() { return this.size; }\n}\nclass Other { size = 1; read() { return this.size; } }\n",
            "Row.size",
            &[
                "a.ts:2 field Row.size",
                "constructor(private size: number) {}",
                "rw Row.grow a.ts:3",
                "r Row.read :4",
            ],
        ),
        (
            "a.rs",
            "pub struct Row {\n    size: u32,\n}\nimpl Row {\n    fn new() -> Row {\n        Row { size: 1 }\n    }\n    fn grow(&mut self) {\n        self.size = 2;\n    }\n}\nfn read(row: &Row) -> u32 {\n    row.size\n}\n",
            "Row.size",
            &[
                "a.rs:2 field Row.size",
                "size: u32,",
                "w Row::new a.rs:6",
                "w Row::grow :9",
                "r read :13",
            ],
        ),
        (
            "a.m",
            "@interface Row : NSObject\n@property (nonatomic) int size;\n@end\n@implementation Row\n- (void)grow { _size = 2; }\n@end\n@implementation Use\n- (int)read:(Row *)row {\n  [row setSize:3];\n  return [row size];\n}\n@end\n",
            "Row.size",
            &[
                "a.m:2 field Row.size",
                "@property (nonatomic) int size;",
                "w Row.grow a.m:5",
                "w Use.read :9",
                "r Use.read :10",
            ],
        ),
    ] {
        let place = root.join(file.replace('.', "-"));
        fs::create_dir(&place)?;
        fs::write(place.join(file), source)?;
        let shown = answer(&place, &["show", field])?;
        assert_eq!(shown.lines().collect::<Vec<_>>(), expected, "{file}");
    }
    // The word alone: one type has it, or a choice; a search names it as well.
    let go = root.join("a-go");
    assert!(
        answer(&go, &["show", "size"])?.starts_with("field a.go:3 Row.size\nfield :7 Other.size")
    );
    assert!(answer(&go, &["find", "size"])?.starts_with("field a.go:3 Row.size\n"));
    assert!(answer(&go, &["show", "Row.width"])?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}
