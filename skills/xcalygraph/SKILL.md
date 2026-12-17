---
name: xcalygraph
description: Code graph CLI, no setup. Before source reads run `xcalygraph find WORDS` (where is X; top hit includes source and neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. Use rg or reads for exact text, known files, logs, non-code.
---

# xcalygraph

Maps any directory (repository, server, documents) from its files, no LLM: the first query builds the index, later ones refresh it. Answers cite `path:line`. Unmarked facts are read from source, `?` facts are inferred. `no static reference` proves absence only with `complete analysis`, not for reflection or outside callers.

## Pick the command

- Behavior described in words ("where is X handled"): `xcalygraph find WORDS`. A clear top hit comes with its source lines and neighbours: answer from it without another call. Otherwise `~` lines show how the leading hits connect (`>line` is the relation's site).
- Where/how: name the symbol that performs the behavior, not its constructor, helper or callee.
- A name you already know: `xcalygraph show NAME` (signature, members, callers, callees, tests); no prefixes or quotes around NAME.
- New codebase or directory: `map` first.
- Who breaks if this changes: `impact NAME` or `impact --diff`; route between two symbols: `path FROM TO`; review/cleanup: `audit`.
- Inside documents (Markdown, PDF, Office): `find`; hits name section or page.
- Exact text, config values, logs: `rg` or a read.

Stop if the answer suffices; otherwise read the cited `path:line`.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; housekeeping: `index`, `ls`, `clean [ROOT...] [--missing]`, `install`, `update [--check]`, `version`; `help [COMMAND]` for every flag.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `Store.Get`, `path:line`, `path::name`, a file path or a unique bare name.

Flags, after the command: `-p GLOB` (only under a path), `-l go,rust`, `-k fn,method`, `--exact` (drop inferred `?` facts), `-b N` (token cap), `-C DIR` (other repository).

## Reading the output

- `<line> <signature>` lines group under file paths (`<line> <name>` after the first two hits); `:N` = same file as the line above. A printed `path:line` works as NAME. Indented below the top hit: `<line> <code>` from its body, `+N lines` left out, `<` caller, `>` callee, `t` test, `r` command to run it.
- Card: `m` member, `f` fields, `^` supertype, `v` implementation, `t` test, `t2` one caller, `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `t` test reaching the change, `r` its test command, `c` file changed without an edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` = inferred diff facts.
- `+N more` means truncated: narrow with `-p`/`-k` or raise `-b`.

Exit codes: 0 answer, 2 usage error, 3 ambiguous NAME (repeat with a candidate), 4 no match. Never commit `.xcalygraph/` (fallback index).
