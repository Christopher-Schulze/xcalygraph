# xcalygraph Deferred Features

Considered and not in `docs/spec.md`, in two groups.

## Open language work

Language depth, frameworks and language meta-knowledge: planned work that needs no trigger. The second column names the proof an entry needs before it ships.

| work | proof |
|------|-------|
| Full type inference (generic instantiation, return types beyond declared ones) or SCIP ingest | correct new edges at unchanged exact and inferred precision on the reference corpora |
| Framework entrypoints beyond file-based routes (code-registered HTTP routes, CLI frameworks, job handlers) | questions about service entrypoints that `map` and `find` miss today are answered, per framework on a public repository |
| Go `//go:embed` pattern resolution to files (directive facts are extracted) | "which files does this binary embed, who uses this asset?" answered from `show`, on a public Go repository |
| Rust source files declared under several `#[path]` module names | a source-proven case where the module name is wrong or missing today, answered correctly |
| TypeScript type-system depth beyond declared types (declaration merging across scripts and namespaces, generic substitution, literal key canonicalization) | correct new edges at unchanged precision on the compiler oracle |
| Rust enum variants as graph targets ("where is this variant built or matched?"; they dominate the compiler's type references, `rg` answers this today) | "where is this variant built or matched?" answered in fewer tokens than `rg` plus `show` on the enum, without crowding other answers |
| Typed operation facts (env read, cookie write, route registration, render, table reference) as annotations or nodes | a frozen behavior miss the words of the source cannot answer; 11 of 14 behavior questions already show the implementing symbol (`scripts/benchmarks/measure-behavior.sh`) and the 3 misses are vocabulary (`register` for `AddCommand`), which operation facts would not fix |
| Property read and write roles (getter against setter of one name) | a source-labelled agent question that needs the access role; two correct and two incorrect inferred facts seen on a pinned corpus, classified in the call recall work |
| Calls inside macro token trees (Rust test macros such as `rgtest!(name, \|dir, cmd\| ...)`, about 200 of ripgrep's missed call pairs) | recovered call pairs on ripgrep at unchanged precision, read from the token tree; no macro expander |
| Property reads as call edges (Python `response.text`, about 87 of httpx's 150 missed pairs) | recovered pairs on httpx at unchanged precision; decided together with property read and write roles |
| Types of callback parameters from the callee's declared callback signature (`streamSSE(c, async (stream) => ...)`, hono) | recovered pairs on hono at unchanged precision |
| Rust receiver types from let bindings, call results and chains (let-bound receivers, inner chain calls and assoc-path receivers without declared types; about 125 missed pairs on ripgrep, oracle run.I80tntcR) | a source-proven rule for the class at unchanged exact and inferred precision on the compiler oracle, or a source-labelled agent question whose answer needs the call |
| Call pairs whose compiler references sit in TypeScript declaration files (axios: 16 of 19 judged pairs, sources and targets in `index.d.ts`/`index.d.cts` or smoke tests against declarations, no implementation call sites) | recovered pairs with an implementation call site at unchanged precision; declaration-only pairs stay out |
| Lua lexical scope (locals, `do` blocks, branch writes, table aliases); a per-reference backward scan cost +87 % instructions on Penlight and quadratic time on large files, and still lost real relations | false facts traced to missing scope removed on a pinned Lua corpus by one linear scope pass, without losing real relations |
| Python parameters as bindings (a parameter shadowing a same-named function); pytest injects fixtures by parameter name, so they need fixture injection alongside | false parameter-shadowing edges measured on a pinned corpus; the 48 corpora showed none, while the bindings alone removed 72 real fixture relations |
| Python assignment bindings activated after their right-hand side (`value = value.next()`); eight new HTTPX edges and three of 644 compiler pairs recovered, below the 0.5-point recall threshold | a source-labelled agent question requiring the missing relation or at least 0.5 percentage point recall gain on a reference corpus |
| Language meta-knowledge (error propagation, cleanup and lifecycle relations) | a real agent task per language that `find`, `show` or a chain cannot answer today, shown on a public repository |

## Deferred

Each entry names the evidence that moves it into the spec.

| feature | trigger |
|---------|---------|
| MCP server | an agent host that cannot run CLI commands, or an evaluation showing better results than CLI plus skill |
| Query daemon / resident memory index | freshness or startup cost misses the latency targets on reference corpora |
| Leiden communities, surprising cross-community edges | evaluation shows module structure insufficient for orientation questions |
| Multi-repository graph | an owner workflow that needs cross-repository queries |
| Audio and video transcription, image OCR and captioning | a local engine without runtime dependencies plus an evaluation showing agent value |
| Live database schema introspection | an owner workflow where schema files in the tree are insufficient |
| Google Workspace and MCP server ingest | an owner workflow that needs them |
| Smaller index through higher shard compression and block-packed postings (measured about 1.5 MB of 20 MB) | a measured quality gain that needs more index bytes than the limit leaves |
| Search terms selected by rarity instead of first occurrence (doubling terms per symbol lowered sealed quality, so truncation is not the limit) | a retrieval miss traced to a term beyond the cap |
| Related-symbol bundle (`ctx`, personalized PageRank; removed because `find` beat it at every budget on the sealed questions) | agent questions whose answer shares no word with the question and is one graph hop from a hit |
| Exact confidence for uniquely resolved call results with a declared return (uniform rule today: call results are inferred; the oracle's inferred strata are at least 98.3 % correct) | agent traces showing follow-up reads caused by the inferred marker |
| Profile-guided optimization of the Rust code on top of the C parser profile (Rust-only: 65.2 against 67.1 G instructions on the reference corpus, 2 to 3 % wall; 11 MB profile per target) | a measured gain above 10 % on top of the C parser profile |
| Clone collapse in `find`: byte-identical hit lines from byte-identical files print once with `= path:line` | the file hash available at query time and a token gain at unchanged required evidence on the frozen questions |
| Attention excerpt in `find`: excerpt lines chosen by their edges to other shown hits instead of the first lines | a proof-chain or behavior miss traced to the excerpt lines |
| Typo-tolerant search | evaluation misses caused by misspelled terms |
| Media durations of WebM, Matroska, MP3 and Ogg | agent questions that need these durations (format is reported) |
| Refresh semantic delta persisted for `impact --diff` (surface and edge diff of the last refresh, answering without git) | measured demand on non-git roots, where `impact --diff` errors today, or the git path above 500 ms on the reference corpus; measured 235 ms including refresh for a one-file change on this repository 2026-12-15 (load about 3), and the tier machinery records no delta today |
| Persisted resolver tables read instead of rebuilt per refresh (sorted name/module columns in the image) | resolve-index above 25 % of one-file refresh wall at quiet load on the reference corpus; measured 14-15 ms of about 100 ms under load 2026-12-15; revisit with TASK 232 per-segment search |
| Segment-wise derive in `search_index` (encode per segment instead of retaining all chunk pieces to the global merge) and the 500 MiB large-tree peak target of TASK 223 | owner reprioritises TASK 223 after the language-optimisation and SIMD passes (parked 2026-12-16); measured limit: 729 MiB derive-search peak on `/Applications` after the terms-per-chunk clearing (`012dfc7`), target 500 MiB unmet; details in TASK 223 Notes |
| PHP complex string interpolation in the fast skim (`"{$expr->call()}"`); such files take the engine path (28 of 463 Laravel corpus files bailed for interpolation, 2026-12-16, TASK 247) | a measured share of PHP traffic where the engine parse dominates build time, or a pinned corpus where calls inside interpolated strings are queried |
