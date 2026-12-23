//! An import reaches the declaration behind the export lines of the modules between them.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::Path;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

type TestResult = Result<(), Box<dyn Error>>;

/// Builds the files and returns the target lines of `show main` as `name path:line`.
fn reached(case: &str, files: &[(&str, &str)]) -> Result<String, Box<dyn Error>> {
    let root = support::exclusive_dir(case)?;
    for (path, text) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
        fs::write(path, text)?;
    }
    let output = support::command(BINARY, &root)
        .args(["show", "main", "-C"])
        .arg(&root)
        .output()?;
    assert!(output.status.success(), "{case}: {output:?}");
    fs::remove_dir_all(&root)?;
    let text = String::from_utf8(output.stdout)?;
    let targets = text.lines().filter(|line| line.starts_with("> "));
    Ok(targets.collect::<Vec<_>>().join("\n"))
}

const LIBRARY: (&str, &str) = (
    "kit/base.ts",
    "export interface Options { size: number }\nexport function tool() {}\nexport default function real() {}\n",
);

#[test]
fn barrels_lead_to_the_declaration() -> TestResult {
    for (case, barrel, import, expected) in [
        (
            "two-lines",
            "import { tool } from './base'\nexport { tool }\n",
            "{ tool }",
            "tool kit/base.ts:2",
        ),
        (
            "two-renames",
            "import { tool as inner } from './base'\nexport { inner as tool }\n",
            "{ tool }",
            "tool kit/base.ts:2",
        ),
        (
            "default-as",
            "export { default as tool } from './base'\n",
            "{ tool }",
            "real kit/base.ts:3",
        ),
        (
            "default-through",
            "export { default } from './base'\n",
            "tool",
            "real kit/base.ts:3",
        ),
        (
            "default-import",
            "import tool from './base'\nexport { tool }\n",
            "{ tool }",
            "real kit/base.ts:3",
        ),
        (
            "type-star",
            "import { tool } from './base'\nexport type * from './base'\nexport { tool }\n",
            "{ tool }",
            "tool kit/base.ts:2",
        ),
        (
            "type-star-type",
            "export type * from './base'\n",
            "type { Options as tool }",
            "Options kit/base.ts:1",
        ),
    ] {
        for spec in ["./kit", "./kit/", "./kit/index"] {
            let main = format!(
                "import {import} from '{spec}'\nexport function main(a: tool) {{ return tool() }}\n"
            );
            let found = reached(
                &format!("exports-{case}"),
                &[LIBRARY, ("kit/index.ts", barrel), ("app.ts", &main)],
            )?;
            assert!(found.contains(expected), "{case} {spec}: {found}");
        }
    }
    Ok(())
}

/// `.` names the directory of the file, not a file called like it.
#[test]
fn a_dot_imports_the_index_of_the_directory() -> TestResult {
    let found = reached(
        "exports-dot",
        &[
            LIBRARY,
            ("kit.ts", "export function tool() {}\n"),
            ("kit/index.ts", "export { tool } from './base'\n"),
            (
                "kit/app.ts",
                "import { tool } from '.'\nexport function main() { tool() }\n",
            ),
        ],
    )?;
    assert_eq!(found, "> tool kit/base.ts:2");
    let found = reached(
        "exports-root-dot",
        &[
            ("base.ts", "export function tool() {}\n"),
            ("index.ts", "export { tool } from './base'\n"),
            (
                "app.ts",
                "import { tool } from '.'\nexport function main() { tool() }\n",
            ),
        ],
    )?;
    assert_eq!(found, "> tool base.ts:1");
    Ok(())
}

/// The importer chooses the name of a default import: a declaration called alike is not it.
#[test]
fn a_default_import_is_what_the_module_exports_as_default() -> TestResult {
    for (case, module, expected) in [
        (
            "named",
            "export function pick() {}\nexport default function real() {}\n",
            "> real lib.ts:2",
        ),
        (
            "identifier",
            "export function pick() {}\nfunction real() {}\nexport default real\n",
            "> real lib.ts:2",
        ),
        (
            "class",
            "export function pick() {}\nexport default abstract class Real {}\n",
            "> Real lib.ts:2",
        ),
        (
            "anonymous",
            "export function pick() {}\nexport default () => pick()\n",
            "",
        ),
        (
            "anonymous-class",
            "export function pick() {}\nexport default class {}\n",
            "",
        ),
        (
            "wrapped",
            "function pick() {}\nexport default memo(pick)\n",
            "> pick lib.ts:1",
        ),
    ] {
        for extension in ["ts", "js"] {
            if extension == "js" && case == "class" {
                continue;
            }
            let library = format!("lib.{extension}");
            let found = reached(
                &format!("exports-default-{case}"),
                &[
                    (&library, module),
                    (
                        &format!("app.{extension}"),
                        "import pick from './lib'\nexport function main() { pick() }\n",
                    ),
                ],
            )?;
            assert_eq!(
                found,
                expected.replace("lib.ts", &library),
                "{case} {extension}"
            );
        }
    }
    Ok(())
}

/// A namespace of a declaration script is there without an import; one of a module is not.
#[test]
fn a_global_namespace_needs_no_import() -> TestResult {
    const HOST: &str = "declare namespace Host {\n  export interface Info { size: number }\n  export function read(path: string): Info\n}\n";
    const USER: &str = "export function main(info: Host.Info) { Host.read('a') }\n";
    let block = format!(
        "export {{}}\ndeclare global {{\n{}}}\n",
        HOST.replace("declare ", "")
    );
    let module = format!("import './other'\n{HOST}");
    let assigned = format!("{HOST}export = Host;\n");
    let exported = HOST.replace("declare", "export declare");
    let local = format!("const Host = {{ read(path: string) {{}} }}\n{USER}");
    let imported = format!("import {{ Host }} from 'host-kit'\n{USER}");
    for (case, files, expected) in [
        (
            "script",
            vec![("host.d.ts", HOST), ("app.ts", USER)],
            "> Host.read host.d.ts:3?\n> Host.Info :2 uses?",
        ),
        (
            "block",
            vec![("globals.ts", block.as_str()), ("app.ts", USER)],
            "> Host.read globals.ts:5?\n> Host.Info :4 uses?",
        ),
        (
            "closest",
            vec![
                ("a/host.d.ts", HOST),
                ("b/host.d.ts", HOST),
                ("b/src/app.ts", USER),
            ],
            "> Host.read b/host.d.ts:3?\n> Host.Info :2 uses?",
        ),
        (
            "assigned",
            vec![("host.d.ts", &assigned), ("app.ts", USER)],
            "",
        ),
        ("module", vec![("host.d.ts", &module), ("app.ts", USER)], ""),
        (
            "exported",
            vec![("host.d.ts", &exported), ("app.ts", USER)],
            "",
        ),
        (
            "imported",
            vec![("host.d.ts", HOST), ("app.ts", &imported)],
            "",
        ),
        // A value hides the functions of the namespace, not its types.
        (
            "local",
            vec![("host.d.ts", HOST), ("app.ts", &local)],
            "> Host.read app.ts:1\n> Host.Info host.d.ts:2 uses?\n> Host app.ts:1 uses",
        ),
    ] {
        let found = reached(&format!("exports-global-{case}"), &files)?;
        assert_eq!(found, expected, "{case}");
    }
    Ok(())
}

/// `api.run = run` makes `run` a member of the value `api`, wherever `run` comes from.
#[test]
fn an_assigned_member_leads_to_its_value() -> TestResult {
    const MAIN: &str = "import api from './api'\nexport function main() { api.run() }\n";
    let api = |lines: &str| {
        format!(
            "import run from './run'\nimport stop from './stop'\nconst api = make()\n{lines}\nexport default api\n"
        )
    };
    for (case, lines, expected) in [
        ("imported", "api.run = run", "> run run.js:1"),
        ("renamed", "api.run = stop", "> stop stop.js:1"),
        (
            "local",
            "function own() {}\napi.run = own",
            "> own api.js:4",
        ),
        ("other-owner", "other.run = run", ""),
        ("conditional", "if (x) { api.run = run }", ""),
        ("changed", "api.run = run\napi.run = stop", ""),
        ("property", "api.run = run.bound", ""),
    ] {
        let api = api(lines);
        let files = [
            ("run.js", "export default function run() {}\n"),
            ("stop.js", "export default function stop() {}\n"),
            ("api.js", api.as_str()),
            ("app.js", MAIN),
        ];
        let found = reached(&format!("exports-member-{case}"), &files)?;
        let member = |line: &&str| !line.starts_with("> api ");
        let members: Vec<&str> = found.lines().filter(member).collect();
        assert_eq!(members.join("\n"), expected, "{case}: {found}");
    }
    Ok(())
}

const BOX: (&str, &str) = (
    "box.js",
    "class Box { static of() {} open() {} }\nfunction parse() {}\nfunction hidden() {}\n",
);

/// `module.exports = ..` of `box.js`, the code of `main.js` and what `main` reaches.
#[test]
fn a_required_module_leads_to_what_it_exports() -> TestResult {
    for (case, exports, main, expected) in [
        (
            "cjs-destructured",
            "module.exports = { parse };",
            "const { parse } = require('./box');\nfunction main() { parse(); }\n",
            "> parse box.js:2",
        ),
        (
            "cjs-renamed",
            "module.exports = { read: parse };",
            "const { read: start } = require('./box');\nfunction main() { start(); }\n",
            "> parse box.js:2",
        ),
        (
            "cjs-class-value",
            "module.exports = Box;",
            "const Crate = require('./box');\nfunction main() { const box = new Crate(); box.open(); }\n",
            "> Box box.js:1\n> Box.open :1",
        ),
        (
            "cjs-static",
            "module.exports = Box;",
            "const Crate = require('./box');\nfunction main() { Crate.of(); }\n",
            "> Box.of box.js:1\n> Box :1 uses",
        ),
        (
            "cjs-value-and-member",
            "exports = module.exports = Box;\nexports.parse = parse;",
            "const Crate = require('./box');\nfunction main() { Crate.parse(); }\n",
            "> parse box.js:2\n> Box :1 uses",
        ),
        (
            "cjs-member-is-not-exported",
            "exports = module.exports = Box;\nexports.parse = parse;",
            "const Crate = require('./box');\nfunction main() { Crate.hidden(); }\n",
            "> Box box.js:1 uses",
        ),
        (
            "cjs-class-without-new",
            "module.exports = Box;",
            "const Crate = require('./box');\nfunction main() { Crate(); }\n",
            "",
        ),
        (
            "cjs-parameter-shadows",
            "module.exports = { parse };",
            "const { parse } = require('./box');\nfunction main(parse) { parse(); }\n",
            "",
        ),
        (
            "cjs-replaced-export",
            "module.exports = { parse };\nmodule.exports = other;",
            "const { read } = require('./box');\nfunction main() { read(); }\n",
            "",
        ),
        (
            "cjs-require-is-local",
            "module.exports = Box;",
            "const require = load();\nconst Crate = require('./box');\nfunction main() { new Crate(); }\n",
            "> Crate main.js:2",
        ),
    ] {
        let source = format!("{}{exports}\n", BOX.1);
        let found = reached(case, &[(BOX.0, &source), ("main.js", main)])?;
        assert_eq!(found, expected, "{case}");
    }
    // `Crate.Lid = Lid` beside `module.exports = Crate`, where both come from other files.
    let index = "const Crate = require('./box');\nconst Lid = require('./lid');\nCrate.Lid = Lid;\nCrate.Many = Lid;\nCrate.Many = Crate;\nmodule.exports = Crate;\n";
    for (case, main, expected) in [
        (
            "cjs-assigned-class",
            "function main() { const lid = new Crate.Lid(); lid.lift(); }\n",
            "> Lid lid.js:1\n> Lid.lift :1\n> Box box.js:1 uses",
        ),
        (
            "cjs-assigned-twice",
            "function main() { new Crate.Many(); }\n",
            "> Box box.js:1 uses",
        ),
        (
            "cjs-never-assigned",
            "function main() { new Crate.Other(); }\n",
            "> Box box.js:1 uses",
        ),
    ] {
        let source = format!("{}module.exports = Box;\n", BOX.1);
        let main = format!("const Crate = require('./index');\n{main}");
        let files = [
            (BOX.0, source.as_str()),
            ("lid.js", "class Lid { lift() {} }\nmodule.exports = Lid;\n"),
            ("index.js", index),
            ("main.js", &main),
        ];
        assert_eq!(reached(case, &files)?, expected, "{case}");
    }
    for (case, index) in [
        ("cjs-forwarded", "module.exports = require('./box');\n"),
        ("cjs-spread", "module.exports = { ...require('./box') };\n"),
        (
            "cjs-picked",
            "module.exports = { parse: require('./box').parse };\n",
        ),
        ("cjs-key", "exports.parse = require('./box').parse;\n"),
    ] {
        let source = format!("{}module.exports = {{ parse }};\n", BOX.1);
        let main = "const { parse } = require('./index');\nfunction main() { parse(); }\n";
        let files = [
            (BOX.0, source.as_str()),
            ("index.js", index),
            ("main.js", main),
        ];
        assert_eq!(reached(case, &files)?, "> parse box.js:2", "{case}");
    }
    Ok(())
}

/// Functions in an object literal are reached through the module that exports the object.
#[test]
fn an_exported_object_leads_to_its_functions() -> TestResult {
    let object = "export const api = { get: () => 1, put() {} }\nexport const idle = { get() {} }\nexport default { load: () => 2, stop() {} }\n";
    for (case, main, expected) in [
        (
            "object-pair",
            "import { api } from './api'\nfunction main() { return api.get() }\n",
            "> api.get api.ts:1\n> api :1 uses",
        ),
        (
            "object-method",
            "import { api } from './api'\nfunction main() { return api.put() }\n",
            "> api.put api.ts:1\n> api :1 uses",
        ),
        (
            "object-namespace",
            "import * as all from './api'\nfunction main() { return all.api.put() }\n",
            "> api.put api.ts:1\n> api :1 uses",
        ),
        (
            "object-default",
            "import tools from './api'\nfunction main() { return tools.load() }\n",
            "> load api.ts:3",
        ),
        (
            "object-shadowed",
            "import { api } from './api'\nfunction main(api: Other) { return api.get() }\n",
            "",
        ),
    ] {
        let files = [("api.ts", object), ("main.ts", main)];
        assert_eq!(reached(case, &files)?, expected, "{case}");
    }
    let required =
        "module.exports = { run: function () {}, walk: () => 1 }\nconst other = { run() {} }\n";
    let main = "const { run } = require('./tools')\nconst all = require('./tools')\nfunction main() { run(); all.walk() }\n";
    let files = [("tools.js", required), ("main.js", main)];
    assert_eq!(
        reached("object-required", &files)?,
        "> run tools.js:1\n> walk :1"
    );
    Ok(())
}

/// `exports` and `imports` of a package name the file, by condition and pattern.
#[test]
fn a_package_names_the_file_behind_a_subpath() -> TestResult {
    let package = r##"{ "name": "kit", "main": "./old.js", "imports": { "#own/*": "./parts/*.js" },
  "exports": { ".": { "import": "./new.mjs", "require": "./new.cjs" }, "./deep": "./parts/a.js",
    "./view/*": { "types": "./dist/types/view/*.d.ts", "default": "./dist/esm/view/*.js" } } }"##;
    for (case, path, main, expected) in [
        (
            "exports-import",
            "main.mjs",
            "import { start } from 'kit'\nfunction main() { start() }\n",
            "> start kit/new.mjs:1",
        ),
        (
            "exports-require",
            "main.cjs",
            "const { start } = require('kit')\nfunction main() { start() }\n",
            "> start kit/new.cjs:1",
        ),
        (
            "exports-subpath",
            "main.ts",
            "import { part } from 'kit/deep'\nfunction main() { part() }\n",
            "> part kit/parts/a.js:1",
        ),
        (
            "exports-source",
            "main.ts",
            "import { pane } from 'kit/view/pane'\nfunction main() { pane() }\n",
            "> pane kit/src/view/pane.ts:1",
        ),
        (
            "imports-own",
            "kit/main.js",
            "import { part } from '#own/a'\nfunction main() { part() }\n",
            "> part kit/parts/a.js:1",
        ),
        (
            "imports-foreign",
            "main.mjs",
            "import { part } from '#own/a'\nfunction main() { part() }\n",
            "",
        ),
    ] {
        let files = [
            ("kit/package.json", package),
            ("kit/old.js", "export function start() {}\n"),
            ("kit/new.mjs", "export function start() {}\n"),
            (
                "kit/new.cjs",
                "exports.start = start\nfunction start() {}\n",
            ),
            ("kit/parts/a.js", "export function part() {}\n"),
            ("kit/src/view/pane.ts", "export function pane() {}\n"),
            (path, main),
        ];
        let expected = expected.replace("new.cjs:1", "new.cjs:2");
        assert_eq!(reached(case, &files)?, expected, "{case}");
    }
    Ok(())
}
