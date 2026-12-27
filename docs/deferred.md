# SilphScope Deferred Features

Considered and not built, in two groups.

## Open language work

Language depth, frameworks and language meta-knowledge: planned work that needs no trigger. The second column names the proof an entry needs before it ships.

| work | proof |
|------|-------|
| Full type inference (generic instantiation, return types beyond declared ones) or SCIP ingest | correct new edges at unchanged exact and inferred precision on the reference corpora |
| Framework entrypoints that TASK 267 left out: filter chains of warp, `map` of `config.ru`, typed resources of Ktor from other files, Quartz, `AsMessageHandler` and the route configuration of Symfony, `argparse` commands that a comparison selects, names of programs from manifests in front of commands, GraphQL resolvers, Drogon, Lapis, Plumber, Dream, Genie | the registration is read with its whole name and handler, per framework on a public repository |
| TypeScript type-system depth beyond declared types (object-literal contextual typing to interface members, type-alias/union resolution, global script namespaces, generic/literal depth; plain `as Name` cast binding types are resolved, TASK 263) | correct new edges at unchanged precision on the compiler oracle |
| TypeScript types that only the evaluation of mapped and conditional types gives (`await client.posts.$get()` of hono, then `res.json()`; TASK 398: 153 of 194 missed call sites in hono, all in its own type tests) | a bounded evaluation of overload inference, `infer` and recursive template types with correct new call sites in a project that uses such a client; there the declaring types lie in a package outside the root, so today no edge is lost |
| Rust calls behind raw pointers, iterators of types with several `into_iter`, closure results, macro-made methods and fields bound in struct patterns of generic enums (TASK 394: at most 19 sites per class in 9,325 judged call sites of four crates) | correct new call sites at unchanged precision on the compiler references of these crates |
| Remaining Rust enum variant uses in patterns and imports, including glob imports and alternations in match arms | recover the missing file-target pairs on the labelled snapshots (411/422 found on ripgrep, 2,062/2,152 on SilphScope) with correct enum ownership, including same-name decoys, and beat `rg` plus `show` for the use-site question |
| Typed operation facts (env read, cookie write, route registration, render, table reference) as annotations or nodes | a frozen behavior miss the words of the source cannot answer; 11 of 14 behavior questions already show the implementing symbol (`scripts/benchmarks/measure-behavior.sh`) and the 3 misses are vocabulary (`register` for `AddCommand`), which operation facts would not fix |
| Python descriptor aliases, inherited accessor overrides and custom decorators beyond same-name property methods | source-labelled reads, writes and deletions with distinct receiver and descriptor owners on public code |
| Property reads as call edges (Python `response.text` already has a `uses` edge where resolved) | additional source-confirmed evidence beyond the existing getter relation, without counting one invocation twice |
| Call pairs whose compiler references sit in TypeScript declaration files (axios: 3 of 19 judged call pairs found, 16 missed, sources and targets in `index.d.ts`/`index.d.cts` or smoke tests against declarations, no implementation call sites) | recovered pairs with an implementation call site at unchanged precision; declaration-only pairs stay out |
| Lua function expressions, callable values returned from factories, rebinding of module tables and metatable dispatch | recover the actual new closure after reassignment on public Lua and Luau code, retain valid lexical targets, distinguish passing a value from executing it, and reject same-name decoys within the extraction budget |
| Python parameters as bindings (a parameter shadowing a same-named function); pytest injects fixtures by parameter name, so they need fixture injection alongside | false parameter-shadowing edges measured on a pinned corpus; the 48 corpora showed none, while the bindings alone removed 72 real fixture relations |
| Python assignment bindings activated after their right-hand side (`value = value.next()`); eight new HTTPX edges and three of 644 compiler pairs recovered, below the 0.5-point recall threshold | a source-labelled agent question requiring the missing relation or at least 0.5 percentage point recall gain on a reference corpus |
| Handlers kept in a field and called later: C# and VB events (`F += H` with `F?.Invoke()`, `AddHandler`), lists of callbacks in Go and Python; notification centers of Objective-C | correct links from the call to the handler with the same field on both ends; the 48 corpora hold five own event fields and five constants with post and observer |
| Procedures of gRPC served by a JavaScript object (`server.addService(proto.PayService.service, { charge })`) | correct handler links on a public service; three procedures of microservices-demo |
| Cards of Protobuf fields, and what a change of a field number, a reused number or a renamed field breaks | an agent question that the generated getters do not answer (247 fields in two corpora) |
| Tables under a new name (`ALTER TABLE venues RENAME TO venue`) | readers of the new name reach the first definition without a second table where a down migration renames it back; 14 statements in sqlc |
| Language meta-knowledge (error propagation, cleanup and lifecycle relations) | a real agent task per language that `find`, `show` or a chain cannot answer today, shown on a public repository |

## Deferred

Each entry names the evidence that moves it into the spec.

| feature | trigger |
|---------|---------|
| MCP server | an agent host that cannot run CLI commands, or an evaluation showing better results than CLI plus skill |
| Query daemon / resident memory index | freshness or startup cost misses the latency targets on reference corpora |
| Leiden communities, surprising cross-community edges | evaluation shows module structure insufficient for orientation questions |
| Query keys as relations (`invalidateQueries({ queryKey: ["posts"] })` to the queries under that key) | a project that writes the keys literally; bulletproof-react, the only one of 48 with such keys, shares them through functions that the graph already follows |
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
| A smallest set of tests for a change (TASK 326) | a real change whose suggested commands take more than ten minutes, or an agent that runs too few tests because of the cap; about half of the direct tests say what they check today |
| What a test checks beyond one assignment, through helpers, or by a part of the result (TASK 352) | an agent that picks a wrong test because `t` says nothing |
| Order of background work against the release of what it uses (TASK 351) | a wrong order in real code that `defer`, `scope` and `release` rows do not show; the search for the plain shape gave 18 candidates in about 27,000 files, all correct code |
| Payload of queues and channels, aliases of handlers (TASK 330) | ten pairs of sender and receiver across files, or 5 % of the pairs lost to an alias |
