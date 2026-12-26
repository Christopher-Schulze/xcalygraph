---
name: silphscope
description: Code graph CLI, no setup. Before source reads run `silphscope find WORDS` (top hit has source, neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. rg/reads for exact text, known files, logs, non-code.
---

# SilphScope

Queries build/refresh a shared temp graph. Check `path:line`. `?` inferred, else source-based. Verify runtime use before deleting even after clean `audit`.

## Pick the command

- Behavior: `find WORDS`. `~` links hits (`>line` relation site).
- Use operations over helpers/constructors/callees.
- `show NAME`: Go `defer` LIFO if reached, `order?` unknown, `:=` write, exits, closures. `scope` syntax, Py `suspend` inside. Line: Py `pass`/guards/handlers (`~:N` same), Java/JS/TS/C#/PHP/Dart, Kotlin/Scala/Groovy/Pascal/Julia `try`, Erlang/Elixir `after`, Swift/Zig `defer`, C `goto`, C++ `decl`, Rust `drop`, Ruby `ensure`, sh `trap`/defs. `find`/`show path:line`: TS `local` + owner. `--all`: uses (`@`, `+N` file byte), Py `sites` (`partial` subset).
- Route/cmd/job: `show "GET /users/:id"`: handler, `behind` guards.
- `show Type.field`: `w` write, `r` read, `rw` both. `--all`: `value` inputs, Py `scope` guard/next, bool writes→exit, `arg1` first, `writes` entries, `discarded` unused result, `?` unknown/choice.
- `impact` NAME, FILE, `--diff`. `audit` review. `path FROM TO`: hops with line, condition, `<` reversed; `--without CHECK` bypass.
- Markdown, PDF, Office: `find`; section/page.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; `index`, `ls [--json]`, `clean [ROOT...] [--missing]` (all idle), `install`, `update [--check]` (check only reports), `version`; `help [COMMAND]` flags.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `path:line`, `path::name`, path or name.

Flags: `-p GLOB` (under path), `-l go,rust`, `-k fn,method`, `--exact` (omit inferred), `-b N` (token cap), `-C DIR` (repo).

## Reading the output

- `<line> <signature>` to `<line> <name>` after 2 hits. `:N` same file. `:5,9+2`: line 9 plus 2. Top: `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` run command.
- `< f a.go:8 if x, caught E`: f calls only if x (innermost two; `unless`: behind an exit), handles E.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test (`checks result:9`), `t2` via caller (`@2` to caller, `@` to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `>8 f` uses f there, `t` test, `r` its command, `c` changed file, no edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` inferred.
- `+N more`: raise `-b`, narrow `-p` or use `--all` (show, impact, audit except 10 hotspots). Audit `used:N` symbol use, `ref:N` file reference. Shallow Git omits roots.

Exit: 0 answer, 2 usage, 3 ambiguous NAME (retry candidate), 4 no match. 5 stale (`--read-only`): omit flag.
