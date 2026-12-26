---
name: silphscope
description: Code graph CLI, no setup. Before source reads run `silphscope find WORDS` (top hit has source, neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. rg/reads for exact text, known files, logs, non-code.
---

# SilphScope

Queries build/refresh a shared temporary graph. Check `path:line`. `?` inferred, else source-based. Before deletion check runtime use despite missing edges or clean `audit`.

## Pick the command

- Behavior: `find WORDS`. If unclear, `~` links hits (`>line` relation site).
- Where/how: name the operation. Avoid constructors, helpers, callees.
- `show NAME`: Go `defer` LIFO if reached, `order?` unknown, `:=` write. Return: registrations. `scope` (Python, Java/JS/TS at line) inner first, at line: Rust `drop`, shell `trap`/definitions (syntax). `find NAME`/`show path:line`: TS `local` + owner. `--all`: uses (`@`, `+N` file byte), Python `sites` (syntax).
- Route, command, job: `show "GET /users/:id"`: handler, `behind` guards.
- `show Type.field`: `w` writes, `r` reads, `rw` both. `--all`: `value` inputs, Python `scope` guard/next, `arg1` first, `writes` entries, `discarded` unused result, `?` unknown/choice.
- Orient: `map`.
- Who breaks? `impact` NAME, FILE, `--diff`. `audit` review. `path FROM TO`: hops with line, condition, `<` reversed; `--without CHECK` bypass.
- Markdown, PDF, Office: `find`; section/page.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; `index`, `ls [--json]`, `clean [ROOT...] [--missing]` (all idle by default), `install`, `update [--check]` (check only reports), `version`; `help [COMMAND]` for every flag.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `path:line`, `path::name`, file path or bare name.

Flags: `-p GLOB` (under path), `-l go,rust`, `-k fn,method`, `--exact` (omit inferred `?`), `-b N` (token cap), `-C DIR` (other repo).

## Reading the output

- `<line> <signature>` to `<line> <name>` after 2 hits. `:N` same file. `:5,9+2`: also line 9 and 2 more. Top hit: `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` run command.
- `< f a.go:8 if x, caught E`: f calls only if x (innermost two; `unless`: behind an exit), handles E.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test (`checks result:9`), `t2` via caller (`@2` to caller, `@` to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `>8 f` uses f there, `t` test, `r` its command, `c` file changed without an edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` = inferred diff facts.
- `+N more`: raise `-b`, narrow `-p` or use `--all` (show, impact, audit except 10 hotspots). Audit `used:N` symbol use, `ref:N` file reference. Shallow Git omits roots.

Exit: 0 answer, 2 usage, 3 ambiguous NAME (retry candidate), 4 no match. 5 stale (`--read-only`): omit flag.
