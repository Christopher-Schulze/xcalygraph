# SilphScope Specification

## 1. Scope

- Purpose: Agent Context Intelligence, verified structural context for AI agents.
- Input: one root directory. Output: a persistent index per root plus command output on stdout.
- Offline and deterministic: no LLM, no network except `update`; the same index and arguments yield byte-identical output.
- Consumer: AI agents through the CLI and the embedded skill (section 10).

## 2. Command line

Syntax: `silphscope <command> [args] [flags]`; flags may also stand before the command, with the same result.

| flag | default | description |
|------|---------|-------------|
| `-C, --root PATH` | nearest ancestor of cwd containing `.git`, else cwd | index root |
| `-b, --budget N` | per command | output budget in tokens; estimate = ceil(bytes / 3); stdout of every query, truncation line, ambiguity candidates and `impact` run commands included, is at most 3N bytes; tiny budgets use a compact or count-free truncation marker, including `{}` for the smallest JSON budgets |
| `--json` | off | JSON Lines instead of text (section 8) |
| `--read-only` | off | never create or refresh the index; exit 5 if missing or stale |
| `--index-dir PATH` | nonempty `$SILPHSCOPE_INDEX_DIR`, else `<system temp directory>/silphscope-<user>` (created mode at most 0700); on actual shared-index location failure, `<root>/.silphscope/` with a one-line notice | index base directory; explicit paths never fall back |
| `-p, --path GLOB` | whole root | keep results whose root-relative path matches GLOB (gitignore glob syntax); repeatable |
| `-l, --lang LIST` | all | comma-separated language ids (section 3) |
| `-k, --kind LIST` | all | comma-separated symbol kinds (section 5) |
| `-d, --depth N` | `show` 1, `impact` 3 | traversal depth of `show` callers and callees and of `impact` |
| `--exact` | off | drop inferred facts |
| `--no-tests` | off | drop `test`, `gen` and `fixture` roles |

| command | arguments | budget | result |
|---------|-----------|--------|--------|
| `map` | none | 2500 | orientation (7.1) |
| `find` | `TERMS...` | 600 | ranked symbols and files, a clear top hit with source and neighbours (7.2) |
| `show` | `NAME [--all]` | 1200 | symbol card (7.4); `--all` lifts per-section caps |
| `impact` | `NAME...` or `--diff [REV]` | 1500 | changed and affected symbols, tests, run commands, files that change together (7.5) |
| `path` | `FROM TO` | 400 | shortest dependency path (7.6) |
| `audit` | none | 2000 | dead code, cycles, stale doc references, env drift, unreferenced assets, hidden coupling, hotspots (7.7) |
| `index` | none | none | explicit build or refresh |
| `ls` | none | none | indexes in the index base: root, size, last use, `missing` when the root is gone, totals |
| `clean` | `[ROOT...] [--missing]` | none | delete verified indexes in the index base; with ROOTs only theirs (also their local index under `<root>/.silphscope/`); `--missing` only those whose root is gone; preserve and report unverified entries |
| `install` | `[--no-link] [--skill-only]` | none | install the running binary, the embedded skill and the Claude Code link (section 10) |
| `update` | `[--check]` | none | self-update the binary, then refresh a stale skill |
| `version` | none | none | binary, index format and installed skill versions |
| `help` | `[COMMAND]` | none | syntax reference |

- Query commands (`map`, `find`, `show`, `impact`, `path`, `audit`) refresh the index first (section 4) unless `--read-only`.
- `impact --diff` verifies each required fact shard against the indexed source hashes and exact file roster; writable queries re-derive damaged shards and retry, while `--read-only` returns exit 5 without writes.
- Filters (`-p`, `-l`, `-k`, `--exact`, `--no-tests`) apply to every query command and restrict seeds, expansions and listed facts alike: every NAME form (an excluded file or `path:line` is no match), `path` searches only the subgraph of included nodes, `impact` traverses the whole graph but lists only included dependents, tests and their run lines, and `map` module sections (cycles, layers, externals) show only modules with an included file. `map` and `audit` cycles are recomputed on that induced module graph so excluded intermediates cannot create a reported cycle. `-k` restricts symbols; a file NAME, file-level facts and import hops stay usable.
- NAME forms: `qualified.name`; `path:line`; `path::name`; bare name (must be unique). Resolution checks the input as a file path first (including the existing `./` alias), then its surrounding-whitespace-trimmed form before locator syntax; a matching file path wins a collision. On a normal NAME miss, `show` resolves local ECMAScript export aliases, reporting ambiguity among eligible declarations and accepting file qualification; unreadable fact shards are errors.
- Aliases: `-h`, `--help` = `help`; `<command> -h|--help` = `help <command>`; `-V`, `--version` = `version`.
- Usage errors: one stderr line `silphscope: <error>; run 'silphscope help'`, exit 2. A reader that closes stdout early is not an error.

| exit code | meaning |
|-----------|---------|
| 0 | answer |
| 1 | runtime error |
| 2 | usage error |
| 3 | ambiguous NAME; candidates listed |
| 4 | no match |
| 5 | index missing, stale, corrupt or written by another extraction, resolver or binary version under `--read-only` |

## 3. Corpus model

| role | detection | indexing |
|------|-----------|----------|
| `src` | file of a language in the language table | extraction per language depth |
| `test` | language test convention (language table) | as `src`; rank weight 0.3 |
| `gen` | first 1 KiB contains `Code generated` with `DO NOT EDIT`, or `@generated` | as `src`; rank weight 0.2; excluded from `map` and `audit` |
| `fixture` | path segment `testdata`, `fixtures`, `__fixtures__` or `__snapshots__` | path only |
| `manifest` | `go.mod`, `go.work`, `Cargo.toml`, `package.json`, `pnpm-workspace.yaml`, `pyproject.toml`, `requirements*.txt`, `pom.xml`, `build.gradle`, `build.gradle.kts`, `settings.gradle`, `settings.gradle.kts`, `*.csproj`, `*.fsproj`, `*.vbproj`, `*.sln`, `*.slnx`, `Gemfile`, `*.gemspec`, `composer.json`, `Package.swift`, `pubspec.yaml`, `mix.exs`, `rebar.config`, `Project.toml`, `DESCRIPTION`, `dune-project`, `build.zig`, `build.zig.zon`, `foundry.toml`, `remappings.txt`, `CMakeLists.txt`, `compile_commands.json`, `tsconfig.json`, `jsconfig.json` | module metadata, dependencies, workspace members, source roots, include directories, entrypoints |
| `config` | `.json`, `.jsonc`, `.yaml`, `.yml`, `.toml`, `.xml`, `.ini`, `.properties`, `.proto`, `.graphql`, `.gql`; `.conf`, `.cfg`, `.cnf`, `.config`, `.service`, `.socket`, `.timer`, `.rules`, extensionless `config` and names ending in `_config`; `Dockerfile`, `*.dockerfile`, `Makefile`, `*.mk`; `.env.example` | key paths and schema facts (section 5); server text retains full-text search |
| `doc` | text and document formats in the language table | headings, links, mentions, searchable text |
| `asset` | `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp`, `.svg`, `.ico`, `.mp4`, `.mov`, `.webm`, `.mkv`, `.avi`, `.m4v`, `.mp3`, `.wav`, `.m4a`, `.ogg` | header metadata; SVG ids and text; incoming references |
| `sensitive` | `.env*` except `.env.example`; `*.pem`, `*.key`, `*.p12`, `id_rsa*`, `id_ed25519*`; anything under `.ssh/`, `.aws/`, `.gnupg/` | path only; content never read |
| `large` | size > 8 MiB; PDF, OOXML, OpenDocument, RTF and legacy Office > 64 MiB | path only |
| `binary` | NUL byte in the first 8 KiB of a file without another role | path only |
| `other` | everything else; JavaScript whose lines of at least 4 KiB hold 90 % of its bytes (bundles) | path only |

- Role precedence, first match wins: `sensitive`, `fixture`, `large`, `manifest`, `gen`, `test`, `src`, `config`, `doc`, `asset`, `binary`, `other`.
- Depth `deep`: grammar-based facts (section 5), module-aware import resolution and the full resolution order (section 6), test map, run lines where section 7.5 defines them. Depth `structural`: symbols, includes and calls from grammar or line patterns; imports by literal path; calls by unique name, inferred.

| language | id | extensions | depth | test convention |
|----------|----|------------|-------|-----------------|
| Go | `go` | `.go` | deep | `_test.go` files; `Test*`, `Benchmark*`, `Fuzz*`, `Example*` functions |
| Rust | `rust` | `.rs` | deep | `#[test]` functions, `#[cfg(test)]` modules, files under `tests/` |
| TypeScript | `typescript` | `.ts`, `.tsx`, `.mts`, `.cts`, `.ets` | deep | `*.test.*`, `*.spec.*`, `*.stories.*`, files under `__tests__/`, `__mocks__/`, `test/`, `tests/`, `e2e/`, `mocks/` |
| JavaScript | `javascript` | `.js`, `.jsx`, `.mjs`, `.cjs` | deep | as TypeScript |
| Vue, Svelte, Astro | `vue`, `svelte`, `astro` | `.vue`, `.svelte`, `.astro` | deep: actual script blocks outside HTML comments and styles as TypeScript or JavaScript; template component tags outside comments, scripts and styles as calls | as TypeScript |
| Python | `python` | `.py`, `.pyi` | deep | `test_*.py`, `*_test.py`, files under `tests/`; `test_*` functions, `Test*` classes |
| Java | `java` | `.java` | deep | files under `src/test/`; classes `*Test`, `*Tests`, `*IT`; `@Test` methods |
| Kotlin | `kotlin` | `.kt`, `.kts` | deep | as Java |
| Scala | `scala` | `.scala` | deep | as Java; classes `*Spec`, `*Suite` |
| Groovy | `groovy` | `.groovy`, `.gradle` | deep | as Java; Spock classes `*Spec` |
| C# | `csharp` | `.cs` | deep | `[Fact]`, `[Theory]`, `[Test]`, `[TestCase]`, `[TestMethod]` methods |
| Visual Basic .NET | `vbnet` | `.vb` | deep | as C# with `<...>` attributes |
| C | `c` | `.c`, `.h` | deep | files `*_test.*`, `test_*.*`, `*_unittest.*`, files under `test/`, `tests/` |
| C++ | `cpp` | `.cpp`, `.cc`, `.cxx`, `.hpp`, `.hh`, `.hxx`, `.h`, `.cu`, `.cuh`, `.metal` | deep | as C; GoogleTest `TEST`, `TEST_F`, `TEST_P`; Catch2 `TEST_CASE` |
| Objective-C | `objc` | `.m`, `.mm`, `.h` | deep | files `*Tests.m`, `*Tests.mm`; `XCTestCase` subclasses |
| Swift | `swift` | `.swift` | deep | files under `Tests/`, `*Tests.swift`; `XCTestCase` subclasses, `@Test` functions |
| Ruby | `ruby` | `.rb`, `.rake` | deep | `*_spec.rb`, `*_test.rb`, `test_*.rb`, files under `spec/`, `test/` |
| PHP | `php` | `.php` | deep | `*Test.php`, files under `tests/`; PHPUnit `test*` methods, Pest `test()`, `it()` |
| Lua | `lua` | `.lua`, `.luau`, `.toc`; extensionless files with `lua` or `luajit` shebang | deep | `*_spec.lua`, files under `spec/`, `test/`, `tests/` |
| Zig | `zig` | `.zig` | deep | `test` blocks |
| Elixir | `elixir` | `.ex`, `.exs` | deep | `*_test.exs`, files under `test/` |
| Erlang | `erlang` | `.erl`, `.hrl`, `.escript` | deep | `*_SUITE.erl`, `*_tests.erl`, files under `test/` |
| Dart | `dart` | `.dart` | deep | `*_test.dart`, files under `test/` |
| Julia | `julia` | `.jl` | deep | files under `test/`; `@testset` blocks |
| R | `r` | `.r`, `.R` | deep | `tests/testthat/test-*.R` |
| OCaml | `ocaml` | `.ml`, `.mli` | deep | files under `test/`, `tests/` |
| Fortran | `fortran` | `.f`, `.F`, `.f90`, `.F90`, `.f95`, `.F95`, `.f03`, `.F03`, `.f08`, `.F08` | deep | files under `test/`, `tests/` |
| Pascal, Delphi | `pascal` | `.pas`, `.pp`, `.dpr`, `.dpk`, `.lpr`, `.inc`, `.dfm`, `.lfm`, `.lpk` | deep | `TTestCase` subclasses |
| Common Lisp | `lisp` | `.lisp`, `.cl`, `.lsp`, `.asd` | deep | files under `test/`, `tests/`, `t/` |
| Solidity | `solidity` | `.sol` | deep | `*.t.sol`, files under `test/` |
| PowerShell | `powershell` | `.ps1`, `.psm1`, `.psd1` | deep | `*.Tests.ps1` |
| Bash | `bash` | `.sh`, `.bash`, `.bats`; extensionless files with `sh`, `bash`, `zsh`, `dash`, `ksh` or `bats` shebang | deep | `.bats` files |
| SQL | `sql` | `.sql` | deep | none |
| Terraform, HCL | `terraform` | `.tf`, `.tfvars`, `.hcl` | deep | `*.tftest.hcl` |
| Robot Framework | `robot` | `.robot`, `.resource` | deep | test cases of `.robot` files |
| Apex | `apex` | `.cls`, `.trigger` | structural | `@isTest` classes and methods |
| Razor | `razor` | `.razor`, `.cshtml` | structural | none |
| Blade | `blade` | `.blade.php` | structural | none |
| EJS | `ejs` | `.ejs` | structural | none |
| Jinja | `jinja` | `.j2`, `.jinja`, `.jinja2` | structural | none |
| COBOL | `cobol` | `.cbl`, `.cob`, `.cobol`, `.cpy` | structural | none |
| XAML | `xaml` | `.xaml` | structural | none |

- Detection: longest suffix wins (`.blade.php` before `.php`). Ambiguous suffixes are decided by content markers in the first 8 KiB, else role `other`: `.h` (Objective-C on `@interface` or `#import`, C++ on `class`, `namespace`, `template` or a C++ sibling with the same stem, else C; a sibling appearing, disappearing, being renamed or ignored reclassifies the unchanged header, so an update equals a fresh build); `.m` (Objective-C on `#import`, `@interface` or `@implementation`); `.inc`, `.pp` (Pascal on `unit`, `procedure`, `function` or `begin`); `.cl` (Common Lisp on a leading `(`); `.cls` (Apex on `class` or `interface` with an access modifier).
- Embedded code: HTML inline classic JavaScript (missing/empty `type`, a JavaScript MIME essence, or a legacy `language` value) and module scripts with literal attribute values are parsed per block with function body terms kept on their owning symbols; external `src`, data blocks, comments, declarations, CDATA, inert `<template>` and `<noscript>` contents, classic `nomodule` scripts and unclosed blocks are omitted. Vue, Svelte and Astro `<script>` blocks are extracted in their language; Markdown fenced code contributes mentions only.
- Ignore rules, lowest to highest precedence: global git excludes (`$XDG_CONFIG_HOME/git/ignore`), `.git/info/exclude`, nested `.gitignore`, nested `.silphscopeignore` (gitignore syntax). `.xcalygraphignore`, the former name, still applies, directly below `.silphscopeignore`.
- Always pruned: `.git`, `.hg`, `.svn`, `node_modules`, `__pycache__`, `graphify-out`, directories containing `CACHEDIR.TAG` or `pyvenv.cfg`, `vendor` next to `go.mod` when `vendor/modules.txt` exists.
- Hidden files are indexed; symlinks are not followed.

## 4. Pipeline

walk -> stat diff -> read, hash and extract changed files from one buffer (parallel) -> write changed fact shards -> resolve changed files and their tier-2 closure, or all facts when a tier-3 trigger fires (parallel per file) -> derive graph, ranks, modules, search index -> write derived data if changed -> answer.

Freshness:

1. A file is unchanged when path, size, mtime_ns and a usable filesystem identity (device, inode, status-change time) equal its stored record and both timestamps are older than the stored index write time minus 2 s. Unknown identity never takes the stat-only shortcut.
2. Otherwise the XXH3-128 content hash decides for files whose content may be read; an equal hash updates only the stat record. Sensitive and oversized files remain path-only.
3. New, changed and deleted files form the change set; an empty change set answers from the existing index without writes.
4. A format or extraction version mismatch triggers a full rebuild.
5. Resolution tiers for a refresh against a valid previous image: tier 1 (every changed surface unchanged) resolves only the changed files; tier 2 (a surface changed) also resolves every file mentioning a changed name plus the module mates and importers of the seeded files; clean outcomes are reconstructed from the previous image. Tier 3, a whole-root resolve on the same mapped data, fires on: a pending rebuild; any added or deleted file; a changed file that can carry manifest facts (by file kind, parseable or not); a role or file-type change; a re-export-bearing changed file under tier 2; a module reassignment against the image; or any verification failure while planning or reconstructing. No dirty-share threshold: at a full seed tier 2 resolves what tier 3 resolves.
6. Quiet fingerprint check (macOS bulk walk): the image stores each walked directory's XXH3-128 over its raw `getattrlistbulk` buffers with the walker's exact attribute set (no fingerprint inside the racy window or after a denied listing) and one record per consulted rule file (in-tree `.gitignore`, own ignore files, `.git/info/exclude`; every ancestor's rule candidates; the global-excludes resolution inputs — the resolved excludes file, captured before the walk via `gitconfig_excludes_path()`, plus the config candidate files the resolution consults (`GIT_CONFIG_GLOBAL`, `$HOME/.gitconfig`, the XDG git config, the system config, the default excludes path), whose stored candidate set and hashes stand in for re-resolving at check time). A quiet check re-hashes each directory buffer and re-stats and re-hashes each rule record, opening directories by component below the root descriptor; any mismatch or doubt runs the entry-level walk for the whole root. Buffer order is not contractual: a reordered buffer only costs the entry-level path. Other platforms always walk entry-level.

- Locking: writers hold an exclusive advisory lock on an unshared regular `<index>/lock` file, waiting at most 30 s before exit 1; symlinks and hard-linked lock files are rejected; readers never lock and map the files current at open time.
- Parallelism: walk, hashing, extraction and per-file resolution run on a work-stealing pool sized to the available cores; one parser and one reusable arena per worker, reset per file.
- IO: files up to 1 MiB are read into a per-worker reusable buffer; larger files are memory-mapped; index files are memory-mapped for reading.

## 5. Extraction

- Deep languages: tree-sitter grammar plus embedded query files (definitions, references, imports); query captures map to fact records; language code only for semantics a query cannot express (module rules, section 6).
- Fast extraction: where a language has a hand-written token skim over the shared lexer, that skim runs first and emits facts byte-identical to the query path (symbols, spans, coverage); on anything it does not understand with certainty it bails per file and the query path runs unchanged. Languages and file shapes without a proven skim use the query path directly. A differential oracle over fixtures, mutated inputs and the frozen corpora proves identity in the gate.
- Structural languages: grammar or line patterns for symbols, includes and calls.
- `config`, `doc`, `asset` files: one format parser per file type; PDF text layer only, no OCR; DOCX and XLSX from their XML parts; audio and video from container headers, no transcription.
- Document coverage: missing required parts, malformed XML, failed PDF text extraction and legacy-parser losses qualify incomplete analysis; encrypted or unreadable documents retain their path and a reason. XML parts are bounded to 16 MiB; CSV/TSV indexing beyond 2,000 rows is explicitly incomplete. PPTX locators follow presentation relationships; OpenDocument preserves explicit whitespace; RTF decodes scoped Unicode fallback and ANSI code pages; legacy DOC/XLS/PPT use compound-file parsers with paragraph/sheet/slide locators, never arbitrary binary string runs.

| fact | fields |
|------|--------|
| symbol | kind, name, parent symbol, line start, line end, signature (one line, whitespace-normalized, body removed, max 160 chars), doc (first sentence of the attached doc comment, max 120 chars; leading shebang directives are excluded), visibility (exported or private), flags (test, entry, generated, Python `NotImplementedError` contract stub) |
| import | module specifier, alias, imported names, line, re-export flag, explicit type-only flag |
| ref | name (identifier or last two segments of a member chain), kind (call, type, inherit, implement), enclosing symbol, line, source byte when known, call arity; Rust records function and impl generic parameters and their source-backed trait bounds; Julia also stores sparse positional direct-variable arguments and marks retained unqualified builtins |
| binding | variable name, declared type as written, enclosing symbol, declaration line, source byte for RHS lookup and optional half-open byte visibility range; captured Rust and ECMAScript locals activate after their initializer, with lexical block/function/closure limits and ECMAScript function-scoped `var`; declared ECMAScript arrays and standard iterables retain their element type for `for...of`; Rust untyped local names may be retained with an empty type for lexical call shadowing; Julia typed parameters retain their full annotation |
| env | variable name, enclosing symbol, line |
| fields | owning type, field names (card content only, no graph nodes) |
| mention | doc heading, backticked identifier or relative path, line |
| link | doc heading, target path, line |
| manifest | module name; dependency name and version requirement; workspace members; source roots; include directories (`compile_commands.json`, `CMakeLists.txt` `include_directories`); entrypoints (package.json `bin` and `scripts`, pyproject `[project.scripts]`, Cargo `[[bin]]`, `src/main.rs`, `src/bin/*.rs`, Gradle `application.mainClass`, `.csproj` `OutputType` `Exe`, SwiftPM executable targets, Dart `bin/`) |
| config | key path (dotted, max depth 6), value kind, line; structured key facts omit values; server text supports INI sections, line directives and semicolon/block directives, with continuation handling and incomplete coverage for malformed or unsupported syntax |
| schema | GitHub Actions jobs and steps (`run`, `uses`); compose services (image, ports, `environment` names, `depends_on`); Kubernetes objects (kind, name, images, env names); OpenAPI operations (method, path, `operationId`); Dockerfile stages (base image, `ENV`, `ARG`, `EXPOSE`, `ENTRYPOINT`, `CMD`); Makefile targets and prerequisites; Protobuf messages, enums, services, rpcs; GraphQL types, interfaces, fields; SQL tables, views, columns, functions, procedures, triggers |
| env def | variable name (never its value), source (`.env.example`, compose, Dockerfile, CI workflow, Kubernetes), line |
| text | text segment with heading path and page, sheet or line, for the search index only |
| asset | format; width and height, or duration |
| asset ref | literal path from code, doc, template or config to an existing file of the root, line |

- Configuration scalar paths cannot escape the indexed root; dynamic values and absolute server paths without a proven root mapping are omitted. JSON and server-text path facts exclude comments. Task execution fields use their existing `runs` relationships without adding redundant file references.

- Symbol kinds: `mod`, `struct`, `class`, `enum`, `iface`, `trait`, `alias`, `fn`, `method`, `const`, `var`, `macro`, `heading`, `table`, `view`, `task` (Makefile target, package script, CI job), `svc` (compose service, Kubernetes workload), `op` (OpenAPI operation; framework route `<kind> <route>` from Next.js App and Pages Router, SvelteKit route files, Next.js middleware, SvelteKit hooks and `"use server"` actions, calling its handler), `option` (Bash short option declared by `getopts`). Protobuf and GraphQL map to `struct`, `enum`, `iface` (service) and `method` (rpc, field resolver).
- Never emitted: locals, parameters, generic type parameters, anonymous functions (their calls count for the enclosing symbol), fields as nodes, symbols without source location.
- JavaScript and TypeScript class expressions do not produce class nodes or heritage edges attributed to an enclosing symbol; named class declarations retain their heritage edges.
- Bash: a literal `getopts` command in a `while` condition emits one `option` symbol per unique ASCII graphic character except `:` and `?`; a single following `:` marks a required argument, and an initial `:` only selects silent error handling. Dynamic or malformed specifications are omitted. The symbol is named `-x`, uses the `getopts` line, and has signature `arg=none|required;case=<line|*:line|none|ambiguous>`; a case line is recorded only for the same option variable, unsupported patterns that may shadow it and multiple matching case statements yield `ambiguous`, and no matching case yields `none`. A literal `trap` action that is one simple name becomes a `calls` reference at the action line; compound action strings are omitted, and signal operands are never references.
- Env reads: Go `os.Getenv`, `os.LookupEnv`; Rust `std::env::var`, `std::env::var_os`, `env!`, `option_env!`; TypeScript/JavaScript `process.env.X`, `process.env["X"]`, `import.meta.env.X`; Python `os.environ[...]`, `os.environ.get`, `os.getenv`; Java, Kotlin, Scala, Groovy `System.getenv`; C#, VB.NET `Environment.GetEnvironmentVariable`; C, C++, Objective-C `getenv`; Swift `ProcessInfo.processInfo.environment[...]`; Ruby `ENV[...]`, `ENV.fetch`; PHP `getenv`, `$_ENV[...]`; Lua `os.getenv`; Zig `std.process.getEnvVarOwned`, `std.posix.getenv`; Elixir `System.get_env`, `System.fetch_env`; Erlang `os:getenv`; Dart `Platform.environment[...]`; Julia `ENV[...]`; R `Sys.getenv`; PowerShell `$env:X`; Bash `$X` and `${X}` of variables never assigned in the file.

## 6. Resolution and derived data

| language | module unit | import resolution |
|----------|-------------|-------------------|
| Go | package directory | `go.mod` and `go.work` module paths plus import path -> directory |
| Rust | module tree from `mod` declarations and file layout; `#[path]` binds a declaration to the exact in-root source file and declared logical module path; crate per `Cargo.toml` target | `use` paths with `crate::`, `super::`, `self::`, workspace crates, `pub use` re-exports |
| TypeScript, JavaScript, Vue, Svelte, Astro | file; JavaScript runtime siblings have separate identities; matching declarations provide API context with concrete runtime symbols taking precedence, without asserting implementation equivalence | relative specifiers with extension and index probing, excluding implicit `.cjs`, `.mjs`, `.cts` and `.mts`; TypeScript source/declaration extension substitution and proven declaration pairs; `tsconfig.json` and `jsconfig.json` `paths` and `baseUrl`, including relative in-root JSON `extends` and direct project references; unresolved parents and unresolved or nested references do not prove aliases; potentially applicable Deno import maps prevent guessing conflicting targets, with a unique `workspace:` dependency retained as an inferred file import and uniquely exported direct call/type references when no TypeScript alias competes, without binding symbols for type or receiver resolution; `package.json` `module`/`main` and workspace source-layout fallbacks, without conditional `exports` evaluation; CommonJS `require` |
| Python | module file or package; source roots: root, `src/`, pyproject package directories | absolute and relative imports, namespace packages, `__init__.py` re-exports |
| Java, Kotlin, Scala, Groovy | package declaration; source roots `src/{main,test}/<language>/` or the path suffix matching the package | single-type, wildcard and static imports; nested imports are restricted to the named outer type; same package without import |
| C#, Visual Basic .NET | namespace; project from `.csproj`, `.vbproj` and `.sln` | `using` and `Imports`, global usings, enclosing and same namespace; partial types merged |
| C, C++, Objective-C | file; header and implementation paired by stem | `#include` and `#import`: relative to the file, then manifest include directories, then `include/` and `src/` probing; C++ namespaces and `using` |
| Swift | SwiftPM target directory from `Package.swift`, else top-level directory | `import` module; whole-module visibility; extensions merged into the extended type |
| Ruby | file; constants by Zeitwerk path convention | `require`, `require_relative`, `load`; autoload paths <-> constant names; reopened classes merged |
| PHP | namespace; PSR-4 roots from `composer.json` | `use` for classes, functions, constants; `require` and `include` with literal paths |
| Lua | file | `require("a.b")` -> `a/b.lua`, `a/b/init.lua`; `.toc` file lists |
| Zig | file; named modules from `build.zig` | `@import` of paths and named modules |
| Elixir | `defmodule` name | `alias`, `import`, `use`, `require`; fully qualified calls |
| Erlang | module = file name | `Module:fun` remote calls, `-import`, `-include` |
| Dart | file; package root from `pubspec.yaml` | `package:` and relative imports, `part` and `part of` |
| Julia | `module` block or file | `include`, `using`, `import` |
| R | file; package from `DESCRIPTION` and `NAMESPACE` | `source` with literal paths, `library`, `pkg::name` |
| OCaml | file module (capitalized file name); libraries from `dune` | `Module.name`, `open`, `include` |
| Fortran | `module` units | `use`, `include` |
| Pascal, Delphi | `unit` | `uses` clauses; forms linked to the unit of the same name |
| Common Lisp | `defpackage` and `in-package`; systems from `.asd` | `package:symbol`, `:use` lists, `.asd` components |
| Solidity | file | `import` paths with `remappings.txt` and `foundry.toml` remappings |
| PowerShell | file; module manifests | dot-sourcing and `Import-Module` with literal paths |
| Bash | file | `source` and `.` with literal paths and paths below the script's own directory, transitive; below an unproven directory the single file with that path end, inferred; Bats `load` |
| SQL | schema object | object names in DDL and DML |
| Terraform, HCL | module directory | `module` blocks with local `source`; `var.`, `local.`, `module.`, `data.` and resource address references |
| Robot Framework | file | `Resource` and `Library` imports; keyword calls |
| Markdown and other docs | file | relative links; backticked identifiers |

Resolution order for a reference, first hit wins:

1. Lexical scope of the file: enclosing and nested definitions -> exact; Rust local bindings shadow item names through the end of their containing block.
2. Name bound by an import, use, include or require -> exported symbol of the resolved module -> exact.
   Captured local value receivers shadow same-named imports for member values and calls; an unknown receiver type does not restore the hidden import.
3. Qualified name (`pkg.Name`, `Type::name`, `Namespace.Type`, `Module:fun`) through the module map -> exact; JavaScript and TypeScript calls through a resolved class name consider only static methods on that class or its supertypes.
4. Same module unit visible without import (Go package, Java package, C# namespace, Swift module, Ruby and PHP autoload roots) -> exact; for Python calls, repeated module-level definitions use the final runtime binding in function bodies (inferred) and the latest prior definition in module- or class-body code (exact).
5. Member call `x.m()`: receiver type from `self`, `this`, `super`; declared types of parameters, fields and variables; constructor and factory expressions (`new T`, `T(...)`, `T::new`, `T.init`, functions with a declared return type) -> method of the type or its supertypes; exact for declared types, inferred for factory return types. JavaScript and TypeScript instance receivers exclude static methods. A receiver call or binding whose result is proven external cannot fall through to same-name method matching.
   Rust receiver chains retain complete declared return syntax: standard Option/Result layers are consumed by unwrap/expect/try operations, while methods with those names on local types follow their declared return. Local wrapper declarations remain distinct from standard wrappers; unknown chains use the ordinary inferred fallback rule.
   Python context targets use declared __enter__/__aenter__ results, inferred, including nominal names, simple quoted forward references and Self. Annotated protocols proven to return the unchanged receiver retain its call-site type, including subclasses and generic self annotations; missing and other unsupported union/generic results stay unknown. Unambiguous member value references from known context results retain inferred confidence. Go nominal composite-literal receivers, including parentheses, address-taking and type arguments, retain their declared type, exact. A receiver chain ending at a member separator is unresolved.
   Python awaited call-result bindings use a unique undecorated async declaration's result, inferred; an unawaited async call is a coroutine, and async context entry is implicitly awaited. Decorated async functions and synchronous awaitable factories do not prove an awaited result type.
6. Method of an interface, trait, protocol or abstract type -> edges to every implementation, inferred, max 10 targets, else one ambiguity notice. A Python method whose complete executable body is an optional docstring plus `raise NotImplementedError` is a contract stub: dispatch to known local concrete overrides, inferred, max 10; no known override stays unresolved and more than 10 is ambiguous.
7. Unique name among the modules the file can see (own and imported modules; the whole root only for languages without module rules; non-test preferred) -> inferred, one rule for every language; calls with unresolved receivers stay unresolved when the member name is common on builtin types (`get`, `len`, `match`, ...).
8. Otherwise no edge; counted per file as ambiguous.

- Rust call namespaces: macro invocations select macro definitions; ordinary calls select value items. Local values do not hide macros. Argument-count selection applies within the chosen namespace.

- Rust symbols retain a directly attached target-family gate: Unix (`unix`, a Unix `target_os`, `target_family = "unix"`) or outside Unix (`not(unix)`, `windows`, `target_os = "windows"`, `target_family = "windows"`/`"wasm"`); a Rust relation excludes a target with the opposite family, while unguarded or otherwise unsupported conditions remain candidates.

- Julia Base dispatch: an unqualified builtin call can target source-defined `Base.name` methods when a declared concrete nominal argument type equals the method annotation at the same position or is its subtype through declared supertype edges; any known type mismatch rejects that candidate. At least one known position must match. When all direct call argument types and each matching candidate's formal types are known, retain only non-dominated, most-specific signatures; otherwise retain compatible partial matches as inferred. Unsupported types cannot establish a match; untyped calls emit no edge.
- TypeScript interface identity: source-proven compatible declarations in one file or in the same proven project-wide global scope and namespace path form one logical type; complete headers and supported members establish compatibility, physical declaration locations remain accessible, unproven declarations stay distinct.
- TypeScript declaration pairing: a top-level exported function in `.d.ts` pairs with one exported `.ts` or `.tsx` implementation only when resolver module identity, callable kind and complete normalized signature-token identity match; only the terminal declaration semicolon is normalized. Both physical symbols remain addressable, and unpaired declarations or overloads stay distinct.
- Import file dependencies: JavaScript value files and TypeScript metadata remain separate; TypeScript value imports retain their declaration provider and concrete value file when distinct; explicit type-only bindings and resolved interface/type-alias bindings select only metadata. Explicit declaration paths retain their identity; declaration-only modules retain their context.
- TypeScript composite receiver fields: direct flat unions of uniquely resolved named source types resolve a member call only when every union arm defines that member; direct flat intersections resolve it when any constituent defines the member. Missing or ambiguous names, optional fields and unsupported composite forms stay unresolved.
- Implementation edges: `impl Trait for Type`, `implements`, `extends`, base and conformance lists, categories and extensions: exact; Go: type method set, including methods promoted from embedded types at their shallowest unique depth, contains every interface method name with equal parameter count: inferred.
- Overload identity: Swift calls compare external argument labels in source order and may omit only parameters with defaults; calls with trailing closures retain argument-count matching. Objective-C messages compare the complete selector, including every keyword and colon; `@selector(...)` resolves matching methods as inferred references because it has no receiver type.
- Contract edges: OpenAPI `operationId`, Protobuf rpc and GraphQL field -> handler whose name matches: `implements`, inferred. Protobuf additionally requires the handler's owning type named after the service (owner words start with the service words: `OrderServiceHandler` serves `OrderService`, `NotOrderService` does not; a handler type embedding a generated type named after the service, such as a `server` embedding `UnimplementedUserServiceServer`, also serves it); a GraphQL `resolve<Field>` handler additionally requires resolver evidence (an owning type or a resolver-named file). Ambiguous or unevidenced matches produce no edge.
- Edge kinds: `calls`, `uses` (value or type reference, including resolved Go `T(x)` conversions), `inherits`, `implements`, `imports` (file -> file or module), `mentions` (doc -> symbol or file), `tests` (test symbol -> symbol it calls), `references` (code, doc, template or config -> file or asset), `runs` (task -> script, entrypoint or task), `queries` (symbol -> SQL object named in a string literal with an SQL keyword).
- Docs: backticked identifier with a unique symbol name: inferred; bare test-only targets need a named test declaration or a preceding file anchor in the same heading scope naming their file; qualified and file-bound names remain eligible; relative path mention or link: exact.
- HTML inline code wholly styled as a variable with `i` or `var` retains searchable text but no bare symbol mention; qualified names, call forms and links remain eligible.
- Bare doc names accept ASCII capitalization variants of lowercase Common Lisp declaration names; matches from other languages remain case-sensitive, collisions remain ambiguous.
- SQL query literals exclude comments identified by the parsed host tree. Table names resolve to their nearest directory definition; multiple candidates with no shared source directory prefix require co-located definitions, otherwise remain ambiguous.
- Confidence: `exact` or `inferred`. Targets outside the root: external dependency per module (name, use count), no node.
- Edges are unique per (source, target, kind); exact wins over inferred.
- Shell `runs` references follow Bash command nodes and proven literal arguments; separators inside quoted text, comments and literal here-document bodies do not introduce invocations; command substitutions are traversed. One YAML event reader supplies decoded scalar quoting, folding, literal-block indentation, mapping paths and source lines to configuration and workflow extraction; aliases, complex keys and unsupported tags record incomplete coverage. Compose string/list commands are process arguments; only explicit shell `-c`/`--command` source is parsed as shell code. Lower Make dollar escaping and the MAKE variable to shell source, retaining other Make values as dynamic expressions. Known interpreter and task-runner argument semantics apply after parsing; unknown arguments preserve their positions without becoming targets. Missing grammar or failed/incomplete parsing records incomplete coverage.

| derived item | definition |
|--------------|------------|
| symbol graph | CSR forward and reverse adjacency over resolved edges |
| rank | PageRank, damping 0.85, 30 iterations, edge weight exact 1.0 and inferred 0.5; `test` and `gen` symbols excluded |
| modules | language module units; module graph = aggregated cross-module edges with counts |
| cycles | strongly connected components with more than one module in the module import graph |
| layers | longest-path level per module on the condensed module DAG |
| entrypoints | Go `main` in package `main`; Rust `main` of bin targets; `main` of Java, Kotlin, Scala, C#, C, C++, Dart and Zig; Swift `@main` and `main.swift`; Python `if __name__ == "__main__"` blocks; manifest entrypoints; executable files with shebang |
| env surface | per variable: definition sites (env def facts) and read sites |
| named sites | source owner and line for configuration keys and inferred document mentions; sorted by name, no symbols or additional search postings |
| tasks | Makefile targets, package scripts, CI jobs and compose services with what they run (`runs`) |
| contracts | API operations (OpenAPI, Protobuf, GraphQL) with their implementing handlers |
| asset refs | referenced files and assets with their referrers |
| test map | symbol -> tests reaching it within 2 `calls` hops |
| dead candidates | private, non-entry, non-test symbols without incoming edges, excluding interface and trait implementations and init hooks; unused exported symbols listed separately |
| stale doc references | doc mentions of identifiers matching no symbol and of relative paths matching no file |
| env drift | variables read without a definition site; variables defined without a read site |
| unreferenced assets | `asset` files without incoming `references` |
| search index | token -> symbol postings from name, parent chain, path, signature, doc, the names of its callers and users (max 16) and body words (tokens of the identifiers, strings, comments and markup of the symbol's syntax-tree byte range, else its lines, its doc comment included, outside nested symbols; CSS literals skipped only in exact `class`/`className` attributes, bound class expressions and recognized class-composition calls (`cn`, `clsx`, `classnames`, `classNames`, `cx`, `twMerge`, `twJoin`, `cva`, `tv`); dynamic identifiers, comments, unrelated literals and nested ordinary-call strings kept; max 64, source role only; one-line and minified symbols included, neighbors on the same line never share words); token -> file postings from text segments, config key paths and words of top-level code |

- Tokenization: body extraction and queries share Unicode alphanumeric boundaries, camelCase/PascalCase and letter-digit splitting; underscores and other non-alphanumerics separate final tokens; Unicode lowercase; light English suffix stripping (`-s`, `-es` after sibilants, `-ies`, `-ed`, `-ing`) applies to ASCII tokens; common code abbreviations and their spelled-out words map to one form (`dir`, `config`, `repo`, `env`, `error`, `context`); an English stopword list applies to query terms only. ASCII text retains the byte-scanned path. File nodes index their leading comment (module documentation) in the doc field.

Git data requires `git` on PATH and a git work tree; otherwise git sections print `! git unavailable`. Cached in the `git` store file keyed by HEAD.

| git item | definition |
|----------|------------|
| diff | `git diff --unified=0 REV` (default `HEAD`, includes the working tree) -> changed line ranges |
| churn | commits touching each file within the last 1000 non-merge commits |
| co-change | file pairs changed together in at least 3 commits with Jaccard >= 0.3; commits touching more than 50 files ignored |
| hidden coupling | co-change pairs without a static edge between the two files |
| hotspots | churn x (1 + max symbol rank in the file), top 10 |

## 7. Query semantics

Detail ladder: `find` (one line per hit, signatures on the first two hits only, a clear top hit with source and neighbours) -> `show` (full card) -> source read at the cited lines.

### 7.1 map

Sections open with `areas`: at most 12 top-level folders by file count (`.` for root files) as `NAME Nf Ns SIZE KIND:COUNT...` with the top 3 contents, `path-only` for files without content analysis, then `excluded NAME...` for top-level folders without an indexed file, VCS folders left out; only without `-p`, `-l` or `--no-tests`.

Sections in priority order: root line (name, files per language, symbol count) -> modules (tree by path, depth max 3; files, symbols, top 3 symbols by rank; max 40 lines) -> entrypoints -> tasks -> hubs (top 10 by rank) -> api contracts -> cycles -> layers -> external dependencies (top 15 by use count) -> env vars (name, read count, definition sources, first read location). Sections other than modules hold max 10 lines; the budget cuts from the lowest-priority section upward.

### 7.2 find

Named evidence: up to two atomic `~ NAME` bundles before search hits for uppercase environment identifiers and dotted config keys. Roles: unique eligible definition, reader, writer, test with source-located call path, supported run command, document mention or heading. Test links: `t` direct, `t2` one caller, `t3` two callers for inferred suite-setup evidence. A setup writer is a unique direct assignment in `before`, `beforeAll` or `beforeEach` sharing a named JavaScript or TypeScript suite with the test. Same-name definitions and document mentions are inferred; `--exact` drops inferred associations. Missing roles indicate no evidence selected under filters. JSON Lines: `evidence` with `name`, `roles` (`role`, `path`, `line`, `confidence`; test `relation` and optional call sites, run `command`) and optional `unavailable`.

Documents: the words of a section (Markdown, text, reStructuredText, Org, AsciiDoc, LaTeX, HTML, PDF, DOCX, XLSX, PPTX, OpenDocument, RTF, legacy DOC, XLS and PPT, first 2,000 rows of CSV and TSV) are the search terms of its heading in a field of their own, up to 256 distinct terms; a longer section or text without headings continues in sections named by their first line, or by their first word when continuing within a line. Every continuation retains the original line locator and heading parent. Section symbols count half their role weight.

Connections: without such a top hit, up to two `~` lines come first and show directed `calls`, `tests`, `inherits`, `implements`, `mentions`, `references`, `runs` and `queries` paths of at most 3 edges between the 6 leading hits, the ones joining most hits first: `~ A path:line >site B path:line`, where `>site` is the relation's line in the node before and `?` marks an inferred edge; search visits at most 512 nodes per hit.

First answer: when the top hit's score is at least 1.3 times the runner-up's, its source follows its line (4 spaces, then line number and code, clipped to 100 characters): a body of at most 8 non-empty lines whole, otherwise its first 4 lines and up to 4 lines naming a query word, then `+N lines`; then up to 3 callers and 3 callees (`<`, `>`), up to 2 tests (`t`, `t2`) and one command to run them (`r`). JSON: `source` records with `line` and `text`, `edge` records.

An explicit, case-insensitive `exact symbol NAME` cue resolves the following identifier through exact symbol lookup; a missing name returns no hits instead of semantic candidates.

1. Tokenize the query; look up exact names for the raw query and each term. Query-only expansions: `-ization` -> `-iz`, `-ation` -> `-at`, `retriev`/`retrieval` -> `get`, other ASCII terms of at least 4 bytes -> the term plus `iz`; retain the original term.
2. Candidates = union of the postings.
3. Score = BM25F (k1 1.2, b 0.75; field weights name 3, body 1.8, parent 1.5, path 1, doc 1, signature 0.5, used by 0.5, document text 1.8; tokens stemmed, code abbreviations and synonyms canonicalized: `remove` and `delete`, `sign in` and `login`, `invalidate` and `refresh`; per term use the higher score of its original and 0.5 x its expansion) times the share of query terms the node matches, + exact-name bonus 5 when the whole query names the symbol, multiplied by the role weight (src 1, test 0.3, gen 0.2, doc 0.5, config 0.5, manifest 0.5, asset 0.3), + 2 x normalized log rank.
4. Order: score descending, then path, line and node ID; files matched by path tokens appear as file lines, unless one of their symbols ranks higher; output keeps the score order, adjacent hits of one file share its path line.

### 7.4 show

Text lines print a symbol's name without its module part, since their `path:line` identifies it (JSON keeps the qualified name), and `:line` right after a line of the same file. Card order: header (path:start-end, kind, name) -> signature -> doc -> members (methods, field names) -> supertypes -> implementations -> incoming edges by rank (callers, referrers, `runs`, `queries`) -> outgoing edges -> tests -> env reads -> ambiguity notices. Each env read appears only on its recorded owner: the symbol card, or the file card when it has no enclosing symbol. Incoming and outgoing edges follow `--depth` hops, indented per hop. Test confidence includes every caller and test edge in the displayed path; an exact alternative wins. `--exact` requires every edge in that path to be exact. Each section max 10 lines unless `--all`.

### 7.5 impact

1. Targets: NAME symbols, or symbols whose line ranges intersect the `--diff` ranges (`git diff --no-renames`, NUL-delimited raw paths and decoded patch paths, deleted files kept). Untracked and historical paths are NUL-delimited; non-UTF-8 paths are skipped. Compare REV and current definitions by file, package, kind, lexical parents and receiver; match complete declaration tokens first, then a unique remaining pair. Ignore formatting and comments, retain literal contents; verify current source against the index. Incomplete current or revision parsing emits a budgeted path-and-side notice, also for excluded paths; incomplete current files are excluded from graph results, and unmatched identities in the same language are uncertain. Unpaired REV definitions are `removed` with REV path and line; ambiguous pairings or unavailable identities are `uncertain?`. A unique cross-file match is `moved?` when a same-directory package, Git rename detection, identical deleted/added content or similar deleted/added files in a file-scoped language with the same nonempty signature support it; similarity requires the longer file to be at least 32 bytes and >=75% byte-weighted matching lines at the same positions, excluding lines shorter than 3 bytes. Cite both REV and current paths and lines. `--exact` omits inferred move and uncertainty records. Exported signature changes are `sig`, or `sig?` on an inferred move. Current symbols whose unresolved call, type, inheritance or value reference names a removed definition or a move across scope are inferred depth-1 dependents (fact shards, no revision index). Diff discovery reads NUL-delimited paths and blob ids only; patch ranges require both current and revision sizes to pass the content policy; rename detection receives literal allowlisted paths whose respective content is eligible. Sensitive, oversized and non-regular Git-object sides are path-only (`path-only revision` or `path-only current`); a missing blob for a known revision object is an error, and an absent old object is a true addition.
2. Affected: reverse BFS over `calls`, `uses`, `inherits`, `implements`, `references`, `queries` up to `--depth`, ordered by depth, then rank. A dependent is exact only when a shortest chain to a target consists of exact edges; otherwise it is inferred, also on every later hop.
3. Tests: tests reaching any target or affected symbol (test map); confidence includes the full test-to-target chain and the final test edge, with an exact alternative winning. `--exact` drops inferred test paths and their run commands. Run lines get their budget reserved first (package-level form, at most half the budget); a run line is precise (test names) only while every later run line still fits in its package-level form (`go test ./pkg`, `cargo test --manifest-path Cargo.toml`, `pytest <path>`, `./gradlew test`, `mvn test`, `swift test`, `dotnet test`, the bare runner); a line fitting in neither form is counted in `+<n> more`.
4. Run lines: Go `go -C <module> test ./<pkg> -run '^(<names>)$'` per module/package (omit `-C` at the query root); Rust `cargo test --manifest-path <Cargo.toml> -- <names>` per manifest; Python `pytest <path>::<function>` or `pytest <path>::<TestClass>::<method>` per file; Java, Kotlin, Scala, Groovy with Gradle `./gradlew test --tests <class>`, with Maven `mvn test -Dtest=<class>`; C#, VB.NET `dotnet test <project> --filter FullyQualifiedName~<name>`; Ruby `bundle exec rspec <path>` or `bundle exec ruby -Itest <path>`; PHP `vendor/bin/phpunit --filter <name>`; Swift `swift test --filter <name>`; Elixir `mix test <path>`; Dart `dart test <path>`; Zig `zig build test`. Shell arguments are quoted as needed. Only tests with a known supported runner and execution context produce `r` lines; all other tests remain `t` facts.

### 7.6 path

Shortest path by layered BFS over forward `calls`, `uses`, `inherits`, `implements`, `imports` edges; among equally short paths the one with the fewest inferred hops wins, ties by adjacency order. Without a directed path it falls back to undirected search (not under `--exact`). One line per hop; a hop is inferred when its edge is inferred or taken against edge direction.

### 7.7 audit

Sections: dead candidates -> unused exports -> cycles -> stale doc references -> env drift -> unreferenced assets -> hidden coupling -> hotspots; each max 15 lines.

### 7.8 Analysis coverage

Each file has a coverage status: complete, parse errors (facts outside error regions stand), match limit (query matches cut short), no grammar (deep language without grammar or query in this build), failed (parser failure or panic) or unreadable (permission denied; other read errors abort the refresh). A coverage line `! coverage: N of T files incomplete (classes): p1 p2 p3 +M; absence unproven` lists severest classes first, at most three paths, deterministic, after the path, language and test filters: `audit` always when any file is incomplete; `show` when the symbol has no incoming edge and `impact` when it has no dependent, counting only files of the target's language family; `map` only for match limit and worse. Complete repositories produce no line; JSON carries it as a `note` record.

## 8. Output format

Text:

- Paths are root-relative with `/`. Symbol lines are grouped under their file line and indented two spaces: `<line> <signature>`, or `<line> <kind> <name>` when a symbol has no signature.
- Text fields double backslashes, escape LF/CR/TAB as `\n`, `\r`, `\t`, and encode other C0/C1 controls (`U+0000`-`U+001F`, `U+007F`-`U+009F`) as four-digit lowercase hexadecimal `\uNNNN`. The representation is reversible, ordinary text is unchanged, and budgets count the rendered UTF-8 bytes.
- No headers, banners or empty fields. Truncation emits one final line `+<n> more` (JSON `{"t":"more","n":<n>}`), whose space is reserved in the budget; when the full footer cannot fit, text uses `+<n>` or `+`, JSON uses `{"t":"more"}` or `{}`. An empty JSON object is exclusively a truncation marker. Only complete lines and complete JSON records are emitted.
- `map` and `audit` open each section with one keyword line: `modules`, `entry`, `tasks`, `hubs`, `api`, `cycles`, `layers`, `ext`, `env`, `dead`, `unused`, `stale`, `drift`, `assets`, `coupling`, `hotspots`.

| marker | meaning |
|--------|---------|
| `<` | incoming: caller, user, importer |
| `>` | outgoing: callee, used value or type, import |
| `^` | supertype or implemented interface or trait |
| `v` | subtype or implementation |
| `t` | test |
| `e` | environment variable read |
| `r` | run command |
| `~` | changed symbol |
| `!` | notice: ambiguity, stale reference, unavailable data, incomplete analysis |
| trailing `?` | inferred fact |
| `+<n> more`, `+<n>`, `+` | truncated remainder; count omitted only when it cannot fit |

JSON Lines (`--json`): one object per line; absent fields omitted.

Record-specific fields: `root` uses `n` for files and `symbols` for symbols; `mod` uses `n` for symbols and `files` for files; `task.runs` lists run targets; `api.sig` is the operation signature and `handlers` lists implementations; `cycle` and `layer` expose `members`; `env` uses `n` for reads, `sig` for definition sources and `path`/`line` for the first read; audit `note` records keep source `path`/`line` separate from `name`, and drift adds `kind` (`read` or `defined`) and `status` (`undefined` or `unread`); coupling uses `path`, `other_path` and `n` (shared commits); hotspots use `path` and `commits`.

| field | type | description |
|-------|------|-------------|
| `t` | string | record type: `sym`, `file`, `source`, `edge`, `chain`, `evidence`, `sec`, `note`, `more`, `root`, `mod`, `cycle`, `layer`, `ext`, `env` |
| `path` | string | root-relative path |
| `text` | string | source line (`source` records) |
| `line`, `end`, `new_line` | int | 1-based source or current line |
| `kind` | string | symbol kind, edge kind or audit drift direction |
| `name` | string | symbol, root/module, reference or finding name |
| `sig` | string | signature or record-specific summary |
| `new_path` | string | current path of an inferred moved definition |
| `sig_change` | string | `changed` when an inferred move also changed its exported signature |
| `doc` | string | doc sentence |
| `rel` | string | edge role (`in`, `out`, `sup`, `sub`, `test`, `env`, `env_write`, `run`, `chg`), map relation (`entry`, `task`, `hub`, `api`) or audit relation from section 7.7 |
| `conf` | string | `exact` or `inferred` |
| `score` | float | ranking score (`find`) |
| `n` | int | record-specific count or depth |
| `symbols`, `files`, `commits` | int | symbol, file or commit count |
| `status`, `other_path` | string | audit drift status; second path in a coupling pair |
| `runs`, `handlers`, `members` | string[] | task targets, API handlers, cycle or layer members |

## 9. Index store

Location: `<index-dir>/<root basename>-<XXH3-64 hex of the canonical root path>/`.

| file | content | rewritten when |
|------|---------|----------------|
| `meta` | format version, extraction version, binary version, canonical root, write time | a refresh has changes |
| `files` | per file: path, size, mtime_ns, optional device/inode/status-change time, content hash, role, language, shard | file set or stat records change |
| `facts/NN` (64 shards by path hash) | per-file source hash and fact records, shard-local string table | a file of the shard changes or its stored facts do not match the file table |
| `derived` | segmented image: interned strings, file and symbol tables, CSR graph, ranks, modules, search index, test map, audit data | derived content changes |
| `used` | empty; its mtime is the last use for `ls` | a writing query when older than an hour |
| `git` | churn, co-change, hotspots keyed by HEAD and analysis version | key changes and git data is requested |
| `lock` | writer lock | never |

- Encoding: little-endian fixed-size records; strings as (offset, length) into string tables; 64-byte aligned sections; header with magic, format version, payload length, block-table checksum (offset 32) and directory checksum (offset 40); the directory has one entry per section plus a final block-checksum table entry (`u32` block count and one XXH3-64 per 64 KiB block per section); fact records include a per-file coverage status, the source XXH3-128 hash, sparse source identities, packed import re-export/type-only flags, exact reference/declaration byte positions, optional half-open binding visibility ranges and Rust Unix/non-Unix gate flags; derived records include validated sparse TypeScript interface groups; fact shard sections deflated; search postings as delta-varint (node, term frequencies) pairs. `derived` is a segmented image (kind `Image`, format 34): 128 segments by the top 7 bits of the 40-bit path hash, each with symbol, outgoing-symbol, outgoing-file and incoming sections (12-byte records, rebased offsets), plus global sections at legacy slots (symbol and adjacency slots empty) including per-file surface hashes, per-file ambiguous names and the persisted name-hash mention index (name hash to files over every reference kind) for tier-1/tier-2 incremental refresh (TASK 217), plus per-directory bulk-listing fingerprints and consulted rule-file records for the quiet freshness check (TASK 232); files are segment-major, symbols keep extraction order inside their file, node numbering stays symbol-first then files.
- Writes: new exclusively created temp file in the same directory (`O_CREAT|O_EXCL`; an existing entry or symlink is skipped, never opened) -> rename; no fsync; unchanged files untouched; install and update use the same primitive. `derived` publication clones the current image (`clonefile`/`FICLONE` where available), patches changed sections (same-length in place, others appended with directory updates), recomputes the block table and checksums, and renames the clone over the original; a whole rewrite replaces patching when no valid image or clone is available or more than half of the file is free space. A checksum mismatch or truncation rebuilds that file.
- Reads: memory-mapped, zero-copy. Open verifies header, directory checksum, section bounds and the block table only; every query block-verifies the global tables and segment symbol sections at open, and the string blob, postings and segment adjacency by touched range on use, memoized per block.
- Listing and safe cleanup recognize the current format and, once there is one, earlier formats with the same envelope; queries require the current format and writable queries rebuild older indexes.

## 10. Skill, install, update

| item | value |
|------|-------|
| source | `skills/silphscope/SKILL.md`, embedded in the binary |
| content | purpose; how the index comes into being; how far facts and empty answers can be trusted; which command fits which question and when `rg` or direct reads are better; every command; NAME forms; useful flags; output markers; exit codes |
| size | max 1000 tokens |
| install | running binary -> `~/.local/bin/silphscope` (`$SILPHSCOPE_INSTALL_DIR`) by temp file plus rename unless it runs from there; skill -> `~/.agents/skills/silphscope/SKILL.md` plus `.version` stamp, written atomically; symlink `~/.claude/skills/silphscope` -> skill directory when `~/.claude` exists and the link is absent (`--no-link` skips it; foreign entries are reported, never replaced); `--skill-only` skips the binary; PATH problems (directory missing from PATH, another binary first) reported, shell files never edited |
| update source | GitHub Releases of the project repository; assets `silphscope-<version>-<os>-<arch>.tar.gz` and `SHA256SUMS` |
| release tag | exactly `v<Cargo package version>`; mismatches fail before the release gate and archive build |
| release build | stage version/platform archives; preserve unrelated destination entries and refuse occupied outputs; publish each output exclusively; checksum only this build's archives |
| update flow | latest release metadata -> download asset -> verify SHA-256 -> smoke test (`version` reports the release) -> atomic replace of the running binary -> `install --skill-only` with the new binary (failure: exit 1 naming the replaced binary and `silphscope install` as the remaining step); when already current, the skill is rewritten if its stamp or content differs |
| progress | phases on stderr when it is a terminal (spinner, download bar with bytes, speed and remaining time, one line per finished phase); off a terminal only the result lines on stdout |
| installer | `install.sh` attached to every release (`releases/latest/download/install.sh`): latest or `--version X.Y.Z`, SHA-256 check, smoke test, then the binary installs itself, the skill and the link; `--no-skill` installs only the binary using an exclusive temporary file beside it and rejects directory targets |
| version mismatch | `version` reports a differing skill stamp or embedded content with a `silphscope install` repair action; `install` and non-check `update` repair differing content; query commands stay silent |
| former name | started as `xcalygraph` (also as the update candidate of 0.2.0), `version` reports that name and `install --skill-only`, the last step of its updater, also puts `silphscope` beside it; every install of the binary then removes the link, skill and binary of the former name once the new binary runs, each only when proven ours, others reported; a foreign `silphscope` in its place stops the migration and keeps the old installation; releases carry the same binary also as `xcalygraph-<version>-<os>-<arch>.tar.gz` |
| platforms | darwin-arm64, darwin-amd64, linux-arm64, linux-amd64 |
| binary location | `~/.local/bin/silphscope` |

Environment: `SILPHSCOPE_INDEX_DIR` sets the index base; `HOME` determines install targets.

## 11. Performance targets

Reference: Apple Silicon laptop, warm filesystem cache, corpus of 8,000 tracked files. Each paired measurement records the input identity, baseline, target and regression boundary justified by the guard or measured variation. Compare like operations and counters.

| metric | target |
|--------|--------|
| full index build | max 6 s |
| freshness check without changes | max 60 ms |
| refresh after a single-file change | max 500 ms |
| query compute (`find`, `show`) | max 10 ms |
| index size | max 30 MB |
| bytes written per single-file change | changed fact shard + file table + patched `derived` sections; max 20 MB |
| peak RSS, full build | max 400 MB |
| skill size | max 1000 tokens |

## 12. Evaluation

Reference corpora: SilphScope itself, the upstream Graphify clone at the pinned commit (Python), one public repository per deep language pinned by commit under `research/corpora/`, private corpora evaluated locally. Edge precision targets per deep language: exact at least 95 %, inferred at least 85 %; structural languages: at least 85 %.

- Tool comparisons share one verified source snapshot identified by paths, content hashes and executable bits. Upstream graph reuse additionally validates package source/version, extraction mode and graph checksum.
- Every evaluation retains source, question and binary identities plus raw observations in an isolated run directory. Failed extraction or queries invalidate the run; existing evidence is preserved.
- Edge-precision strata are `(corpus, source language, edge kind, confidence)`. Source language is the `FileType` of the `GraphFile` containing the edge source; missing types use `unknown`, and target language is recorded separately.
- Precision manifests are JSON Lines. Each populated stratum records its full edge population and selects the 50 lowest SHA-256 ranks, or every edge when the population is smaller. The sample ID is that rank over ordered, length-prefixed fields for schema, corpus and revision, source snapshot, SilphScope and sampler source/binary identities, edge classification, source and target graph-node IDs, and source and target locators/signatures. The complete source-line SHA-256 and byte length are recorded separately and do not affect the rank; source text previews contain at most 500 Unicode scalar values. Corpus paths are root-relative.
- `scripts/benchmarks/sample-precision.sh` samples every public corpus configured in `scripts/benchmarks/corpora.tsv`, SilphScope and the pinned Graphify source snapshot. It validates the exact configured cohort and retains verified source and sampler identities, one pending adjudication row per sample, raw JSONL, and logs in a new local `.cache/task192-manifests/run.*/` with `.keep`; existing output paths are never overwritten. Graphify remains comparison material and is not source evidence.
- Non-oracle review: `sample-precision.sh --review RUN_DIRECTORY DECISIONS_JSONL NEW_OUTPUT_DIRECTORY` selects at most 100 frozen IDs per language/kind/confidence, balanced across available corpora by ID rank; verifies snapshots and source lines; applies explicit ID-bound verdicts and reasons into a new ledger. Reports retain sparse/single-corpus counts, pending rows and unknowns; source review does not imply current-binary or compiler proof.

| metric | definition |
|--------|------------|
| hit@5 | share of questions whose expected symbol or file appears in the first 5 results of `find` |
| tokens per answer | output tokens of the command that answers the question |
| rg baseline | tokens of `rg` output plus the file reads an agent needs to reach the expected location |
| upstream baseline | hit@5 and tokens of `graphify query` on the same corpus |
| edge precision | share of judged emitted edges a compiler index confirms (`scripts/benchmarks/measure-edge-oracle.sh`, per corpus, language, edge kind and confidence); kinds without a compiler oracle use source inspection of sampled strata |
| edge recall | share of compiler-resolved in-repo references (distinct source file and callable or type target) that have an edge; Rust enum variants report apart as `recall-variants` |
| agent success | share of questions a headless Codex run (`codex exec`, `gpt-6-luna`, reasoning effort `max`) answers with the expected location and symbol; arms: no tool (`rg` and reads), Graphify skill, SilphScope skill; 3 runs per question and arm |
| agent cost | tokens (input, output, reasoning), tool calls and wall time per agent run, from the `--json` trace |

Compiler-reference agreement requires a unique physical target and compiler source ranges proving caller ownership. Missing/ambiguous identities remain unknown; percentages exclude unknowns and report their denominators. Recall is source-file/target coverage across emitted edge kinds, with ambiguous pairs reported separately; references on their definition line remain eligible.

Question sets: `scripts/benchmarks/questions/<corpus>.tsv` with columns question, expected location (`path:line` or qualified name); sets for private corpora under `scripts/benchmarks/questions/private/` (gitignored).

Sealed evaluation: `scripts/benchmarks/questions/sealed/manifest.json` records corpus revisions/content hashes, case hashes, prior tuning exposure and answer budgets. JSON Lines cases carry id, question, family and required locator groups; each group contains acceptable source alternatives with path, declaration line, name and file/evidence hashes. Multi-location success requires every group; absent-symbol negatives count returned locators as false positives. File hit@5, exact locator coverage and final agent-answer correctness remain separate metrics. Same-author exposure and question correlation are explicit limitations; inspected sealed sets become development data.

## 13. Deferred features - See docs/deferred.md
