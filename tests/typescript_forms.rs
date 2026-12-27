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
    Ok(())
}
