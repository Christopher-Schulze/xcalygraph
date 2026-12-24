---
name: silphscope
description: Code graph CLI, no setup. Before source reads run `silphscope find WORDS` (where is X; top hit includes source and neighbours), `show NAME` (callers, callees, tests), `impact NAME`, `map`. Use rg or reads for exact text, known files, logs, non-code.
---

# SilphScope

Queries build and refresh a central temporary graph on demand, no LLM. Check `path:line` citations. `?` means inferred, otherwise source-based. Missing edges and `audit` never prove safe deletion. Remove filters and check runtime or external use.

## Pick the command

- Behavior in words: `silphscope find WORDS`. Answer from a clear top hit with source and neighbours. Otherwise `~` links hits (`>line` locates the relation).
- Where/how: name the symbol that performs the behavior, not its constructor, helper or callee.
- Known caller, symbol or test: `silphscope show NAME`. `--all` lists every use (`@`, `+N` file byte).
- New codebase or directory: `map` first.
- Who breaks? `impact NAME`, `impact FILE`, `impact --diff`. Review with `audit`. `path FROM TO` follows dependencies (test calls too). `<` is reverse.
- Inside documents (Markdown, PDF, Office): `find`; hits name section or page.
- Exact text, config values, logs: `rg` or a read.

Need more? Read the cited `path:line`.

## Commands

`map`, `find TERMS...`, `show NAME`, `path FROM TO`, `impact NAME... | --diff [REV]`, `audit`; housekeeping: `index`, `ls [--json]` (graph browser or JSON Lines), `clean [ROOT...] [--missing]` (all idle by default, totals and skips), `install`, `update [--check]` (repairs missing Claude link if `~/.claude` exists, check only reports), `version`; `help [COMMAND]` for every flag.

NAME: `pkg.Type.Method`, `crate::mod::fn`, `Store.Get`, `path:line`, `path::name`, a file path or a unique bare name.

Flags: `-p GLOB` (only under a path), `-l go,rust`, `-k fn,method`, `--exact` (drop inferred `?` facts), `-b N` (token cap), `-C DIR` (other repository).

## Reading the output

- Under each path, `<line> <signature>` becomes `<line> <name>` after two hits. `:N` reuses the last file. `:5,9+2`: also used on line 9 and 2 more. Use `path:line` as NAME. Top hit details include `<line> <code>`, `+N lines` omitted, `<` caller, `>` callee, `t` test, `r` run command.
- Card: `m` member, `<m` its user, `f` fields, `^` supertype, `v` implementation, `t` test, `t2` via caller (JSON `n` 1/2, `@2` test to caller, `@` caller to target), `e` env read, `w` env write, `!` notice. `~ NAME` (JSON `evidence`) bundles setting roles. `t3`: two callers, suite setup. `-role`: none selected.
- `impact`: `t` test reaching the change, `r` its test command, `c` file changed without an edge (`shared/commits`); `moved?`/`sig?`/`uncertain?` = inferred diff facts.
- `+N more`: truncated. `: --all -b N` shows the rest in N tokens, else narrow by `-p`/`-k` or raise `-b`.

Exit codes: 0 answer, 2 usage error, 3 ambiguous NAME (repeat with a candidate), 4 no match. 5 stale (`--read-only`): rerun without it.
