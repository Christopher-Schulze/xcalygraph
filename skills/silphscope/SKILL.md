---
name: silphscope
description: Code graph CLI, no setup. Before source reads run `silphscope find WORDS` (where is X; top hit includes source and neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. Use rg or reads for exact text, known files, logs, non-code.
---

# SilphScope

Queries build/refresh a shared temporary graph. Check `path:line`. `?` inferred, else source-based. Missing edges and `audit` never prove safe deletion. Check runtime use.

## Pick the command

- Behavior: `silphscope find WORDS`. Clear hit: source and neighbours. Else `~` links hits (`>line` relation site).
- Where/how: name the operation. Avoid constructors, helpers, callees.
- `show NAME` for symbols. `find NAME` or `show path:line`: TS `local` fn in parent fn. `--all`: uses (`@`, `+N` file byte), Python `sites` (syntax only).
- Route, command, job: `show "GET /users/:id"`: handler, `behind` guards.
- `show Type.field`: `w` writes, `r` reads, `rw` both. `--all`: `value` inputs, `arg1` first, `writes` entries, `discarded` unused result, `?` unknown/choice.
- Orient: `map`.
- Who breaks? `impact NAME`, `impact FILE`, `impact --diff`. Review with `audit`. `path FROM TO`: hops with line, condition, `<` reversed; `--without CHECK` finds a bypass.
- Docs (Markdown, PDF, Office): `find`; hits name section or page.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; `index`, `ls [--json]`, `clean [ROOT...] [--missing]` (all idle by default), `install`, `update [--check]` (check only reports), `version`; `help [COMMAND]` for every flag.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `path:line`, `path::name`, a file path or a bare name.

Flags: `-p GLOB` (only under a path), `-l go,rust`, `-k fn,method`, `--exact` (drop inferred `?` facts), `-b N` (token cap), `-C DIR` (other repository).

## Reading the output

- `<line> <signature>` becomes `<line> <name>` after 2 hits. `:N` reuses the last file. `:5,9+2`: also used on line 9 and 2 more. Top hit: `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` run command.
- `< f a.go:8 if x, caught E`: f calls only if x (innermost two; `unless`: behind an exit), handles E.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test (`checks result:9`), `t2` via caller (`@2` to caller, `@` to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `>8 f` uses f there, `t` test, `r` its command, `c` file changed without an edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` = inferred diff facts.
- `+N more`: raise `-b`, narrow `-p` or use `--all` (show, impact, audit except 10 hotspots). Audit `used:N` symbol use, `ref:N` file reference. Shallow Git omits roots.

Exit codes: 0 answer, 2 usage error, 3 ambiguous NAME (repeat with a candidate), 4 no match. 5 stale (`--read-only`): rerun without it.
