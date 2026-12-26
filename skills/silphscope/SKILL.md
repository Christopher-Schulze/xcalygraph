---
name: silphscope
description: Code graph CLI, no setup. Before source reads run `silphscope find WORDS` (where is X; top hit includes source and neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. Use rg or reads for exact text, known files, logs, non-code.
---

# SilphScope

Queries build and refresh a shared temporary graph on demand. Check `path:line` citations. `?` means inferred, otherwise source-based. Missing edges and `audit` never prove safe deletion. Check runtime use.

## Pick the command

- Behavior in words: `silphscope find WORDS`. Answer from a clear top hit with source and neighbours. Otherwise `~` links hits (`>line` locates the relation).
- Where/how: name the symbol that performs the behavior, not its constructor, helper or callee.
- Known caller, symbol or test: `silphscope show NAME`. `--all` lists every use (`@`, `+N` file byte).
- Route, command, job: `show "GET /users/:id"`: handler, `behind` guards.
- Field or property: `show Type.field`: `w` writes, `r` reads, `rw` both.
- New codebase: `map` first.
- Who breaks? `impact NAME`, `impact FILE`, `impact --diff`. Review with `audit`. `path FROM TO`: hops with line, condition, `<` reversed; `--without CHECK` finds a bypass.
- Documents (Markdown, PDF, Office): `find`; hits name section or page.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; `index`, `ls [--json]`, `clean [ROOT...] [--missing]` (all idle by default), `install`, `update [--check]` (check only reports), `version`; `help [COMMAND]` for every flag.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `path:line`, `path::name`, a file path or a bare name.

Flags: `-p GLOB` (only under a path), `-l go,rust`, `-k fn,method`, `--exact` (drop inferred `?` facts), `-b N` (token cap), `-C DIR` (other repository).

## Reading the output

- Under each path, `<line> <signature>` becomes `<line> <name>` after two hits. `:N` reuses the last file. `:5,9+2`: also used on line 9 and 2 more. Use `path:line` as NAME. Top hit details: `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` run command.
- `< f a.go:8 if x, caught E`: f calls only if x (innermost two; `unless`: behind an exit), handles E.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test (`checks result:9`), `t2` via caller (`@2` to caller, `@` to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `>8 f` uses f there, `t` test, `r` its command, `c` file changed without an edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` = inferred diff facts.
- `+N more`: truncated. Use `--all` (show, impact, audit except top 10 hotspots) and raise `-b`, or use `-p`. Shallow Git omits roots.

Exit codes: 0 answer, 2 usage error, 3 ambiguous NAME (repeat with a candidate), 4 no match. 5 stale (`--read-only`): rerun without it.
