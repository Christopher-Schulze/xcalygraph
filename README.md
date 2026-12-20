# SilphScope

**Agent Context Intelligence: the code graph built for AI agents.**

One static binary turns any repository into a precise, verifiable map of symbols, calls, imports, implementations and tests, and answers an agent's structural questions in a few hundred tokens. No LLM, no service, no runtime dependencies.

[![CI](https://github.com/Christopher-Schulze/xcalygraph/actions/workflows/ci.yml/badge.svg)](https://github.com/Christopher-Schulze/xcalygraph/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Christopher-Schulze/xcalygraph?color=2563eb)](https://github.com/Christopher-Schulze/xcalygraph/releases)
[![Rust](https://img.shields.io/badge/Rust-stable-B7410E?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![Languages](https://img.shields.io/badge/languages-60-111827)](#languages)

[Install](#install) · [Why](#why) · [Commands](#commands) · [Benchmarks](#benchmarks) · [Languages](#languages) · [How it works](#how-it-works) · [Documentation](docs/documentation.md) · [Releases](https://github.com/Christopher-Schulze/xcalygraph/releases)

An agent tracing a change needs to know where a symbol is defined, who calls it and which tests reach it. SilphScope brings those links together with `path:line` references the agent can check.

## Install

**macOS & Linux**

If the [latest release](https://github.com/Christopher-Schulze/xcalygraph/releases/latest) is still 0.2.0, **build from source** to use `silphscope`. The 0.2.0 installer uses the previous command name.

```bash
curl -fsSL https://github.com/Christopher-Schulze/xcalygraph/releases/latest/download/install.sh | bash
```

**Build from source**

```bash
git clone https://github.com/Christopher-Schulze/xcalygraph && cd xcalygraph
cargo build --release --locked && target/release/silphscope install
```

SilphScope installs its binary to `~/.local/bin`, maintains a single agent skill in `~/.agents/skills/silphscope/` and links it for Claude Code automatically when `~/.claude` exists. `silphscope update` keeps both in sync. The first query builds the index. See [installation and releases](docs/documentation.md#installation-and-releases).

## Why

- **Built for agents**: dense, line-oriented output with a stable vocabulary, a token budget on every query, and the most relevant facts first. No decoration, no prose.
- **Verifiable context.** Follow relationships back to their source locations. Inspect individual call sites and test paths with `show --all`. Inferred relationships are marked `?`.
- **Change impact.** Trace affected symbols, discover tests that reach them and get suggested test commands.
- **Controlled context size.** Set an output budget with `-b`, narrow results by path, language or symbol kind, and exclude inferred relationships with `--exact`.
- **Automatically up to date.** Every query checks for changes and reuses existing analysis. No background process, no file watcher, no manual reindexing. Use `--read-only` to prevent automatic updates.
- **Fast and lean**: parallel tree-sitter extraction, a zero-copy memory-mapped index, content hashes per file, atomic shard rewrites.
- **Deterministic**: the same tree always gives byte-identical output.
- **Self-contained**: one binary with the agent skill embedded. No LLM calls, no interpreter, no service, no network except `update`.

## Try it

```sh
silphscope map                      # layout, entrypoints, tasks, hubs
silphscope find "where are requests authenticated"
silphscope find SILPHSCOPE_INDEX_DIR # configuration evidence in this repository
silphscope impact --diff            # what your uncommitted changes affect
```

## Commands

| command | answers |
|---|---|
| `map` | How is this repository laid out and run? Languages, largest modules with their top symbols, entrypoints, tasks (Makefile, scripts, CI jobs, services) with what they run, hubs, API operations and framework routes with their handlers, cycles, layers, external dependencies, env vars. |
| `find TERMS...` | Where is X? Ranked symbols and files (BM25F plus graph rank). A named environment variable or qualified configuration key can show its definition, reads, writes, documentation and relevant tests together. |
| `show NAME [--all]` | What is X? Signature, doc, members, fields, supertypes, implementations, callers, callees, tests, env reads. |
| `impact NAME... \| --diff [REV]` | What does this change affect? Dependents, tests reaching them, test commands to run. |
| `path FROM TO` | How does A reach B? The shortest dependency path. |
| `audit` | What should be cleaned up? Dead code, unused exports, cycles, stale doc references, env drift, unreferenced assets, files changed together without a static link, hotspots. |
| `index`, `ls`, `clean`, `install`, `update`, `version`, `help` | Index control and housekeeping, installation, self-update, versions, syntax. |

`-b N` allows up to N estimated tokens (3 bytes each). Use `-p`, `-l` and `-k` to filter by path, language and kind. `silphscope help` lists all flags. NAME accepts qualified names, `path:line`, file paths or a unique bare name.

## Benchmarks

### Context quality

**SilphScope retrieved every required definition in 208 of 216 searches (96.3%)** with one `find` text response per question. Another 24 searches checked for symbols known to be absent.

| Search task | SilphScope | Graphify |
|---|---:|---:|
| Single-definition retrieval | **100%** (144/144) | 45.8% (66/144) |
| Multi-definition retrieval | **88.9%** (64/72) | 26.4% (19/72) |
| Missing-symbol detection | **100%** (24/24) | 50% (12/24) |
| Output budget compliance | **100%** (240/240) | 10.4% (25/240) |

Both tools received a 600-token budget. We counted a search as complete only if it returned every required definition. We scored the saved Graphify 0.9.97 responses in full, including those exceeding 1,800 bytes.

The [240 development questions](scripts/benchmarks/questions/sealed/manifest.json) cover eight public repositories. They measure source-location coverage. [Earlier Codex runs](docs/documentation.md#measured-results) measured final answer accuracy and total token use separately.

### Performance

**SilphScope** checks for changes on each search. The last column measures the cost of updating the index after adding one function to an existing file.

| Repository | Files indexed | Initial indexing | Search | One-file update |
|---|---:|---:|---:|---:|
| [ripgrep](https://github.com/BurntSushi/ripgrep/tree/91f5d22ef48bde459d90a8c7dbeab416e97d0f2b) | 225 | 209 ms | 7.5 ms | 68.6 ms |
| [Tokio](https://github.com/tokio-rs/tokio/tree/5fb19a83dcd29e63fbd1c185c3a478607b67bd67) | 900 | 405 ms | 13.1 ms | 169 ms |
| [VS Code](https://github.com/microsoft/vscode/tree/7c72ad73f2ddda8ff3036e6e7ec7d6e1e5e7295e) | 21,739 | 15.49 s | 60.9 ms | 9.27 s |
| [Linux 3.0](https://cdn.kernel.org/pub/linux/kernel/v3.x/linux-3.0.tar.xz) (historical) | 36,771 | 44.06 s | 159 ms | 17.87 s |

We ran **Graphify 0.9.97** on the same ripgrep and Tokio sources with the same search terms and edits. Its default update also generates HTML and a report.

| Repository | Initial indexing | Search | One-file update |
|---|---:|---:|---:|
| ripgrep | 2.81 s | 296 ms | 2.57 s |
| Tokio | 8.40 s | 638 ms | 9.09 s |

We stopped two builds at 180 seconds. SilphScope did not finish Linux 6.12 and Graphify did not finish VS Code. We did not time Graphify on either kernel source tree.

Measured December 21, 2026 with SilphScope [50536aa](https://github.com/Christopher-Schulze/xcalygraph/commit/50536aac5f69ced48d07ff899aa6e127a208d81b). Times include CLI startup. Index and update times are medians of three runs on ripgrep and Tokio and single observations on the larger projects. Search times are medians on an unchanged index at a requested budget of 600 tokens. We searched for `SearcherBuilder`, `JoinSet`, `DisposableStore` and `try_to_wake_up` respectively.

## Languages

About 60 languages and formats, each resolved by its own module rules rather than by name matching alone.

<details>
<summary>Depth per language</summary>

| language | depth |
|---|---|
| Go | packages, `go.mod` and `go.work` modules, receivers, interfaces satisfied by method sets, build-tag variants |
| Rust | module tree, workspace crates, `use` paths and re-exports, traits and impls, `cfg` variants |
| Python | dotted modules and packages, `src/` layout, absolute and relative imports, aliases, docstrings, env reads |
| TypeScript, JavaScript, JSX, TSX | `tsconfig` paths, `package.json` exports and workspaces, CommonJS, re-exports, React components, hooks and context providers |
| Next.js, SvelteKit | file-based routes (`page /products/[id]`, `GET /api/posts`, `load /login`), middleware, hooks and server actions, each calling its handler, so `impact` of a component lists the pages rendering it |
| Vue, Svelte, Astro | script blocks and template component usage; Svelte markup expressions, directives and `$store` reads; SvelteKit `$lib` |
| Java | packages, single-type, wildcard and static imports, implicit `this`, overloads by argument count, JUnit tests, Gradle and Maven test commands, framework entrypoints |
| Kotlin | as Java, plus extension functions narrowed by receiver type, objects and companions, trailing lambdas |
| Scala, Groovy | packages and imports as Java; Scala objects, traits and package-qualified calls; Groovy scripts and Spock specifications |
| C#, Visual Basic .NET | namespaces, `using`/`Imports` (aliases, global usings), partial types, extension methods, overloads with optional parameters, xUnit/NUnit/MSTest tests, `dotnet test` filters, framework entrypoints |
| C, C++, CUDA, Metal | include resolution with CMake and `compile_commands.json` include directories, declarations mapped to definitions, namespaces, out-of-line members, virtual dispatch, function pointers and macro bodies |
| Objective-C, Swift | classes, protocols, messages and selectors; SwiftPM modules, extensions, XCTest and `@Test`, `swift test` filters |
| Ruby, PHP | Ruby constants, modules and `require`, RSpec and Minitest commands; PHP namespaces, `use`, traits, typed property chains, PHPUnit filters |
| Lua, Zig | `require` bindings and `.toc` manifests; Zig `@import` bindings, `build.zig` named modules, `test` blocks |
| Elixir, Erlang | modules by full name, `alias`/`import`/`use`, remote and piped calls, multi-clause functions, OTP callbacks; `m:f()` remote calls, `-include`, `mix test` paths |
| Dart | `package:` imports, `export` and `part` libraries, constructor and call-result typing, `dart test` paths |
| Julia, R, OCaml | Julia modules, `using`/`include`; R packages from `DESCRIPTION`, `pkg::f`, testthat namespaces; OCaml file modules, `.mli` declarations, `open` |
| Fortran, Pascal and Delphi, Common Lisp | Fortran modules and `use`; Pascal units, class methods, DFM/LFM form event handlers; Lisp packages, `defpackage` uses, ASDF systems, generic functions |
| Solidity | Contracts, remappings, modifiers, events, Foundry tests |
| PowerShell, Robot Framework | PowerShell modules and dot-sourcing; Robot keywords resolved to resources and Python libraries |
| Apex, Razor, Blade, EJS, Jinja, COBOL, XAML | structural depth: classes, methods, triggers, components, views, template includes and blocks, COBOL paragraphs and copybooks, XAML handlers to code-behind |
| Bash | functions, commands as calls, sourced files, env reads, literal `trap` handlers and `getopts` short options with argument and `case` facts |
| OpenAPI, Protobuf, GraphQL | operations, rpcs and fields matched to the code handlers that implement them |
| Terraform | resources, data sources, variables, locals, outputs and modules by address, with references and local module imports |
| SQL | tables, views and functions from DDL; `queries` edges from code that names them in SQL strings |
| Config and env | key paths of JSON, YAML, TOML, XML, INI and properties files; env definitions from `.env.example`, Dockerfiles, compose, GitHub Actions and Kubernetes against code reads (values never stored) |
| Markdown, reStructuredText, Org, AsciiDoc, LaTeX, HTML, text | headings, links, includes and inline-code mentions resolved to files and symbols (the basis of stale doc detection) |
| PDF, Word, Excel, PowerPoint, OpenDocument, RTF, legacy Office, CSV | outlines, heading styles, sheets and slides as headings; all text searchable by section through `find` |
| Images, SVG, audio, video | dimensions and durations from headers, SVG ids; literal paths in code, templates and config become `references`, so `audit` lists unreferenced assets |

</details>

## How it works

```
walk (gitignore aware, parallel) -> stat diff -> hash candidates -> extract changed files in parallel
  -> rewrite affected fact shards -> resolve all facts to one symbol graph -> rank, modules, cycles, layers, search index
  -> derived file (fixed-size records, memory-mapped, read zero-copy)
```

- **Extraction** uses fast scanners for common language patterns, tree-sitter queries for syntax and dedicated readers for documents and assets.
- **Resolution** follows each language's module rules: lexical scope, imports, the same module, receiver typing through bindings, call results and field chains, then interface and trait dispatch.
- **Storage**: SilphScope keeps one disposable graph per project in a private temporary `silphscope/graphs/` directory. Queries refresh it on demand. `silphscope ls` lets you inspect and remove individual graphs. `silphscope clean` clears all verified idle graphs.
- **Correctness gates**: golden fact and edge fixtures per language, byte-identical output across thread counts, edge precision and recall against compiler indexes, and a retrieval evaluation against Graphify.

SilphScope is a clean-room Rust rewrite of a selected subset of [Graphify](https://github.com/Graphify-Labs/graphify), redesigned around one question: how much useful, verifiable context does the agent get per token?

## Status

The release installer and `silphscope update` use published [GitHub Releases](https://github.com/Christopher-Schulze/xcalygraph/releases). Build from source to try work on `main` ahead of the latest release. Run `silphscope version` to see the binary, index format and installed skill versions. Format changes trigger an index rebuild.

## License

[MIT](LICENSE) Copyright (c) 2026 Christopher Schulze.
