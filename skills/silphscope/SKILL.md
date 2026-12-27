---
name: silphscope
description: Code graph CLI, no setup. Before reads use `silphscope find WORDS` (top source + links), `show NAME` (callers/callees/tests), `impact NAME`, `map`. rg/read exact text, known files, logs, non-code.
---

# SilphScope

Auto-index in shared temp. Check `path:line`. `?` inferred, else source-based. Verify before deletion.

## Choose

- `find` behavior. `~` links hits (`>line` site). Prefer operations to helpers.
- `show NAME`: Go `defer` LIFO if reached, `pending` pre-defer (#1 first), `init`, `order?`, `:=`. `scope` line: Py yield/pass/guard/call/except/exits (~:N same), JS/TS catch/.catch, Java/C#/PHP/Dart/Kotlin/Scala/Groovy/Pascal/Julia/ObjC/Apex/VB.NET `try`, Erlang/Elixir `after`, R `on.exit`, Lisp `unwind-protect`, Swift/Zig `defer`, C `goto`, C++ `decl`, Rust `drop`/`?`/`Err`, Ruby `ensure`, sh `trap`/defs. `find`/`show path:line`: TS `local` + owner. `--all`: uses (`@`, `+N` file byte), Py `sites` (`partial`).
- `release x` (C/C++/C#/Go/Java/Kotlin/Py/Swift/JS/TS): `open` exit lacks it, `to` receiver.
- Route/cmd/job: `show "GET /users/:id"` handler, `behind` guards.
- `show Type.field`: `w` write, `r` read, `rw` both. `--all`: `value` inputs, Py `scope` guard/next, bool writes→exit, `arg1` first, `writes` entries, `discarded` unused result, `?` unknown/choice.
- `impact` file/symbol/`--diff`. `audit` review. `path FROM TO`: hops, sites, guard, `<` reversed; `--without CHECK` bypass.
- Markdown/PDF/Office: `find`; section/page.

## Commands

`map`, `find TERMS...`, `show NAME...`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; `index`, `ls [--json]`, `clean [ROOT...] [--missing]` (idle), `install`, `update [--check]` (report), `version`; `help [COMMAND]` flags.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `path:line`, `path::name`, path, name, env var.

Flags: `-p GLOB` (path), `-l go,rust`, `-k fn,method`, `--exact` (no inferred), `-b N` (cap), `-C DIR` (repo).

## Output

- `<line> <signature>` to `<line> <name>` after hit 2. `:N` same file. `:5,9+2`: 9 plus 2. Top: `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` command.
- `< f a.go:8 if x, caught E`: f calls only if x (inner 2; `unless` after exit), catches E. Go `returns call/slot` pre-defer.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test (`checks result:9`), `t2` via caller (`@2` to caller, `@` to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `coverage` `path-only`/`metadata`/failure: no counts.
- `impact`: `>8 f` uses f, `?` per cause. Go diff uses pre-defer. `t` test, `r` run, `c` co-change only. `moved?`/`sig?`/`uncertain?` inferred.
- `+N more`: raise `-b`, narrow `-p` or `--all` (show, impact, audit except 10 hotspots). Audit `used:N` uses, `ref:N` file refs.

Exit: 0 answer, 2 usage, 3 ambiguous (pick one), 4 no match. 5 stale (`--read-only`): omit flag.
