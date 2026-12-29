//! `find`: ranked symbols and files, one line each (`docs/documentation.md`, Query semantics).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::output::{Value, Writer};
use super::{Filter, Index, Node, evidence, path, show};
use crate::domain::filetype::FileType;
use crate::domain::graph::EdgeKind;
use crate::domain::search::{self, B, FIELD_WEIGHTS, FIELDS, K1};
use crate::infra::scan::read_source;
use crate::infra::store::derived::{Derived, PostingRecord};

const EXACT_NAME_BONUS: f32 = 5.0;
const RANK_WEIGHT: f32 = 2.0;
/// BM25 scales by the share of query terms a node matches (coordination): a node covering
/// three of five terms in its body beats one matching a single term in its name.
const COORD_EXPONENT: f32 = 1.0;
const EXPANSION_WEIGHT: f32 = 0.5;
/// Hits below this share of the top score are noise.
const RELEVANCE_FLOOR: f32 = 0.05;
/// Source lines of the first answer and the width they are clipped to.
const EXCERPT_LINES: usize = 8;
const EXCERPT_WIDTH: usize = 100;
/// The top hit gets its source only when it leads the runner-up by this factor: then it is right
/// in about 78 % of the sealed questions, below it in about 38 %, and the list serves better.
const DOMINANCE: f32 = 1.3;
/// Leading hits searched for connections, and the connections shown.
const CHAIN_HITS: usize = 6;
const MAX_CHAINS: usize = 2;
/// Callers and callees of the first answer, each.
const NEIGHBOURS: usize = 3;
/// Tests of the first answer, with one command to run them.
const TESTS: usize = 2;
const CARD_INDENT: usize = 2;
/// Leading hits of an answer with their full signature.
const DETAILED_HITS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub node: u32,
    pub score: f32,
}

/// Score candidates and reserve early positions for complementary operations.
pub fn search(index: &Index, filter: &Filter, query: &str) -> Vec<Hit> {
    let Some(name) = exact_symbol_name(query) else {
        return search_terms(index, filter, query);
    };
    let exact: HashSet<u32> = super::names::lookup(index, filter, name)
        .into_iter()
        .filter(|&node| matches!(index.node(node), Node::Symbol(_)))
        .map(|node| index.derived.interface_canonical(node))
        .collect();
    if exact.is_empty() {
        return Vec::new();
    }
    let mut hits = search_terms(index, filter, name);
    hits.retain(|hit| exact.contains(&index.derived.interface_canonical(hit.node)));
    hits
}

fn exact_symbol_name(query: &str) -> Option<&str> {
    let mut words = query.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if intent_word(word).eq_ignore_ascii_case("exact")
            && words
                .peek()
                .is_some_and(|next| intent_word(next).eq_ignore_ascii_case("symbol"))
        {
            words.next();
            return words
                .next()
                .map(exact_name_token)
                .filter(|name| !name.is_empty());
        }
    }
    None
}

fn intent_word(word: &str) -> &str {
    word.trim_matches(|character: char| !character.is_alphanumeric() && character != '_')
}

fn exact_name_token(word: &str) -> &str {
    word.trim_matches(|character: char| {
        matches!(
            character,
            '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '?' | '!'
        )
    })
    .trim_end_matches(['.', ',', ';', ':', '?', '!'])
}

/// For a list of identifiers, a declaration is stronger evidence than
/// another body that happens to mention every name in the list.
fn identifier_list(query: &str) -> bool {
    let mut count = 0;
    for word in query.split_whitespace() {
        let word = exact_name_token(word);
        if !word.contains('_') && !word.chars().skip(1).any(char::is_uppercase) {
            return false;
        }
        count += 1;
    }
    count > 1
}

fn paired_request(query: &str) -> bool {
    let mut both = false;
    for word in query.split_whitespace() {
        if word.eq_ignore_ascii_case("together") || (both && word.eq_ignore_ascii_case("and")) {
            return true;
        }
        both |= word.eq_ignore_ascii_case("both");
    }
    false
}

fn joined_query(query: &str) -> bool {
    query
        .split_whitespace()
        .any(|w| w.eq_ignore_ascii_case("and") || w.eq_ignore_ascii_case("together"))
}

/// Compare normalized names without changing the indexed vocabulary.
/// Stemming leaves an extra doubled consonant in scanning and the
/// nominal suffix in inspection.
fn operation_term(term: &str, token: &str) -> bool {
    if matches!(
        term,
        "find" | "locat" | "both" | "together" | "its" | "their"
    ) {
        return false;
    }
    term == token
        || (token.len() >= 4
            && (term.strip_suffix("ion") == Some(token)
                || term.strip_suffix("ation") == Some(token)))
        || (token.len() >= 3
            && term.len() == token.len() + 1
            && term.starts_with(token)
            && token.as_bytes().last() == term.as_bytes().last())
}

const PAIR_WINDOW: usize = 512;
const MAX_PARTNERS: usize = 32;

fn calls(index: &Index, node: u32) -> impl Iterator<Item = &super::EdgeRecord> {
    index
        .derived
        .outgoing(node)
        .iter()
        .filter(|edge| edge.kind() == EdgeKind::Calls && edge.is_exact())
        .take(MAX_PARTNERS)
}

/// A producer and a consumer can share a caller. The return and parameter
/// spelling are ranking evidence only: neither order nor data flow is proven.
fn producer_hit(index: &Index, terms: &[String], hits: &[Hit]) -> Option<usize> {
    let [first, second, ..] = hits else {
        return None;
    };
    for (caller, consumer) in [(first, second), (second, first)] {
        let Some(site) = calls(index, caller.node).find(|edge| edge.node == consumer.node) else {
            continue;
        };
        let Node::Symbol(target) = index.node(consumer.node) else {
            continue;
        };
        let Some((_, params)) = index.string(target.signature).split_once('(') else {
            continue;
        };
        let Some((params, _)) = params.rsplit_once(')') else {
            continue;
        };
        let mut buffer = String::new();
        for edge in calls(index, caller.node).filter(|e| e.line < site.line) {
            let Node::Symbol(source) = index.node(edge.node) else {
                continue;
            };
            let Some((_, result)) = index.string(source.signature).rsplit_once("->") else {
                continue;
            };
            let mut matched = false;
            search::for_each_word(result, |word| {
                if word.starts_with(char::is_uppercase)
                    && params
                        .split(|c: char| !c.is_alphanumeric() && c != '_')
                        .any(|p| p == word)
                {
                    search::for_each_token(word, &mut buffer, |token| {
                        matched |= terms.iter().any(|term| {
                            term == token
                                || token.len() == 3 && term.strip_suffix('s') == Some(token)
                        });
                    });
                }
            });
            if matched
                && let Some(rank) = hits.iter().position(|h| {
                    h.node == edge.node && h.node != caller.node && h.node != consumer.node
                })
            {
                return Some(rank);
            }
        }
    }
    None
}

fn term_mask(text: &str, terms: &[String], buffer: &mut String) -> u64 {
    let mut mask = 0;
    search::for_each_token(text, buffer, |token| {
        if let Some(i) = terms.iter().position(|term| operation_term(term, token)) {
            mask |= 1 << i;
        }
    });
    mask
}

/// Require evidence from the first clause in a caller of the named callee.
fn matching_caller(
    index: &Index,
    hits: &[Hit],
    callee: u32,
    terms: &[String],
    wanted: u64,
    buffer: &mut String,
) -> Option<usize> {
    let file = index.file_index_of(callee);
    index
        .derived
        .incoming(callee)
        .iter()
        .take(MAX_PARTNERS)
        .filter_map(|edge| {
            if edge.kind() != EdgeKind::Calls || !edge.is_exact() || edge.node == callee {
                return None;
            }
            let Node::Symbol(caller) = index.node(edge.node) else {
                return None;
            };
            if caller.file != file
                || !caller.kind().is_callable()
                || term_mask(index.string(caller.signature), terms, buffer) & wanted == 0
            {
                return None;
            }
            hits.iter().position(|h| h.node == edge.node)
        })
        .min()
}

/// Look for complementary operations called by a leading result, directly or
/// via another leading result in the same file.
fn called_pair(
    index: &Index,
    terms: &[String],
    clauses: [u64; 2],
    hits: &[Hit],
) -> Option<(usize, usize)> {
    let mut buffer = String::new();
    let leaders = &hits[..hits.len().min(10)];
    for root in leaders {
        let local = |edge: &&super::EdgeRecord| {
            index.file_index_of(edge.node) == index.file_index_of(root.node)
        };
        let children = || calls(index, root.node).filter(local);
        let nested = children()
            .filter(|e| leaders.iter().any(|h| h.node == e.node))
            .flat_map(|e| calls(index, e.node).filter(local));
        let mut sides = [None, None];
        for edge in children().chain(nested).take(MAX_PARTNERS) {
            let Node::Symbol(child) = index.node(edge.node) else {
                continue;
            };
            if !child.kind().is_callable() || child.line == 0 {
                continue;
            }
            let Some(rank) = hits.iter().position(|h| h.node == edge.node) else {
                continue;
            };
            let name = term_mask(index.string(child.name), terms, &mut buffer);
            let mask = name | term_mask(index.string(child.doc), terms, &mut buffer);
            for side in 0..2 {
                let distinct = clauses[side] & !clauses[1 - side];
                let evidence = (mask & distinct).count_ones() + (name & distinct).count_ones();
                if evidence > 0
                    && sides[side].is_none_or(|(n, i)| evidence > n || evidence == n && rank < i)
                {
                    sides[side] = Some((evidence, rank));
                }
            }
        }
        if let [Some((left, a)), Some((right, b))] = sides
            && a != b
            && left + right >= 3
        {
            return Some((a.min(b), a.max(b)));
        }
    }
    None
}

/// Preserve the leading result and prefer evidence for both requested operations.
/// Only candidates already ranked under the active filters can move forward.
fn complementary_hits(
    index: &Index,
    filter: &Filter,
    query: &str,
    terms: &[String],
    hits: &mut [Hit],
) {
    if terms.len() > u64::BITS as usize || hits.len() < 3 {
        return;
    }
    let limit = hits.len().min(PAIR_WINDOW);
    let hits = &mut hits[..limit];
    if !joined_query(query) {
        if terms.len() > 1
            && terms
                .iter()
                .any(|t| matches!(t.as_str(), "feed" | "flow" | "pass"))
            && let Some(pos) = producer_hit(index, terms, hits)
        {
            hits[2..=pos].rotate_right(1);
        }
        return;
    }
    // Outgoing records are target-sorted by the segment permutation.
    let linked = |from: u32, to: u32| {
        let edges = index.derived.outgoing(from);
        let start = edges.partition_point(|edge| edge.node < to);
        edges[start..]
            .iter()
            .take_while(|edge| edge.node == to)
            .any(|edge| {
                filter.edge(edge) && matches!(edge.kind(), EdgeKind::Calls | EdgeKind::Tests)
            })
    };
    let mut buffer = String::new();
    // Bound comparison work even when every hit belongs to the same module.
    let mut candidates = smallvec::SmallVec::<[(usize, u32, u64, bool); MAX_PARTNERS]>::new();
    let mut best = None;
    let mut clauses = [0u64; 2];
    let mut side = 0;
    let mut directed = false;
    search::for_each_token(query, &mut buffer, |token| {
        if matches!(token, "and" | "together") {
            side = 1;
        } else if let Some(i) = terms.iter().position(|term| term == token) {
            clauses[side] |= 1 << i;
            directed |= side == 1 && matches!(token, "call" | "invok" | "delegat");
        }
    });
    let repeated = clauses[0] & clauses[1];
    let independent = repeated == 0 && terms.iter().any(|t| t == "both");
    let mut separate = [None, None];
    let mut caller_pair = None;
    for (pos, hit) in hits.iter().enumerate() {
        let Node::Symbol(symbol) = index.node(hit.node) else {
            continue;
        };
        if !symbol.kind().is_callable() {
            continue;
        }
        let mut mask = 0u64;
        let mut noun = 0u64;
        let mut complete = true;
        search::for_each_token(index.string(symbol.name), &mut buffer, |token| {
            if let Some(i) = terms.iter().position(|term| {
                operation_term(term, token)
                    || directed
                        && token.len() >= 4
                        && term
                            .strip_suffix("er")
                            .is_some_and(|stem| operation_term(stem, token))
            }) {
                mask |= 1 << i;
            } else if !search::is_stopword(token) {
                complete = false;
                if independent
                    && token.len() >= 5
                    && let Some(i) = terms
                        .iter()
                        .position(|term| term.strip_suffix('y') == Some(token))
                {
                    noun |= 1 << i;
                }
            }
        });
        if independent && (mask | noun) != 0 {
            for (side, clause) in clauses.iter().enumerate() {
                let full = complete && mask.count_ones() >= 2;
                if separate[side].is_some_and(|(_, prior)| prior || !full)
                    || (mask | noun) & !clause != 0
                {
                    continue;
                }
                let mut supported = mask | noun;
                if supported.count_ones() < 2 {
                    supported |= term_mask(index.path_of(hit.node), terms, &mut buffer);
                }
                if (supported & clause).count_ones() >= 2 {
                    separate[side] = Some((pos, full));
                }
            }
        }
        if mask == 0 {
            continue;
        }
        if directed
            && complete
            && mask.count_ones() >= 2
            && mask & !clauses[1] == 0
            && caller_pair.is_none()
        {
            let caller = matching_caller(
                index,
                hits,
                hit.node,
                terms,
                clauses[0] & !mask,
                &mut buffer,
            );
            caller_pair = caller.map(|other| (pos.min(other), pos.max(other)));
        }
        for &(other, file, prev, prior_complete) in &candidates {
            if file != symbol.file {
                continue;
            }
            let covered_terms = (mask | prev).count_ones();
            let shared = (mask & prev).count_ones();
            let mut covered = complete && prior_complete;
            if mask & !prev == 0 || prev & !mask == 0 {
                // A repeated operation can name a base and its qualified sibling.
                if mask == prev || mask & prev & repeated == 0 || covered_terms < 3 {
                    continue;
                }
                let Node::Symbol(peer) = index.node(hits[other].node) else {
                    continue;
                };
                let (base, variant, exact) = if mask & !prev == 0 {
                    (symbol, peer, complete)
                } else {
                    (peer, symbol, prior_complete)
                };
                let suffix = index
                    .string(variant.name)
                    .strip_prefix(index.string(base.name));
                if !exact
                    || peer.parent != symbol.parent
                    || !suffix.is_some_and(|rest| {
                        rest.starts_with('_') || rest.starts_with(char::is_uppercase)
                    })
                {
                    continue;
                }
                covered = true;
            }
            if !covered && other >= DETAILED_HITS {
                continue;
            }
            let related = linked(hits[other].node, hit.node) || linked(hit.node, hits[other].node);
            if !related && (!covered || shared == 0) {
                continue;
            }
            let score = (covered, shared, covered_terms, related);
            if best.is_none_or(|(prior, _, _)| score > prior) {
                best = Some((score, other, pos));
            }
        }
        if candidates.len() < MAX_PARTNERS
            && (complete || pos < DETAILED_HITS || mask & repeated != 0 && mask.count_ones() >= 3)
        {
            candidates.push((pos, symbol.file, mask, complete));
        }
    }
    let distinct = match separate {
        [Some((a, left)), Some((b, right))] if left || right => Some((a.min(b), a.max(b))),
        _ => None,
    };
    let pair = best
        .filter(|((covered, ..), _, _)| *covered || distinct.is_none())
        .map(|(_, a, b)| (a, b))
        .or(caller_pair)
        .or_else(|| {
            if !independent {
                return None;
            }
            called_pair(index, terms, clauses, hits)
                .filter(|&(_, b)| b > DETAILED_HITS)
                .or(distinct)
        });
    if let Some((a, b)) = pair {
        if a > 0 {
            hits[1..=a].rotate_right(1);
        }
        let slot = if a == 0 { 1 } else { 2 };
        hits[slot..=b].rotate_right(1);
    }
}

fn search_terms(index: &Index, filter: &Filter, query: &str) -> Vec<Hit> {
    let mut terms = search::query_terms(query);
    for word in query.split_whitespace().map(exact_name_token) {
        let spelling = if word.eq_ignore_ascii_case("c++") {
            "cpp"
        } else if word.eq_ignore_ascii_case("c#") {
            "csharp"
        } else {
            continue;
        };
        if !terms.iter().any(|term| term == spelling) {
            terms.push(spelling.to_owned());
        }
    }
    if terms.is_empty() {
        return Vec::new();
    }
    let derived = &index.derived;
    let symbol_count = index.symbol_count();
    let node_count = derived.node_count() as f32;
    let averages = derived.averages();
    let lengths = derived.lengths();
    let mut postings: Vec<(Vec<PostingRecord>, Vec<PostingRecord>)> = terms
        .iter()
        .enumerate()
        .map(|(i, term)| {
            let exact = derived.postings(term);
            // A phrase like "virtual node" can appear as "vnode" in a name.
            // Avoid guessing a contraction from prose alone.
            if term.len() >= 4
                && term.is_ascii()
                && let Some(next) = terms.get(i + 1).filter(|s| s.len() >= 3)
            {
                let mut contraction = format!("{}{next}", &term[..1]);
                search::stem(&mut contraction);
                let short = derived.postings(&contraction);
                if short.iter().any(|p| p.tf(search::NAME) > 0) {
                    return (exact, short);
                }
            }
            let expanded = expanded_term(term, terms.len() > 1)
                .map(|word| derived.postings(&word))
                .unwrap_or_default();
            // Some nouns lose the vowel of the verb (filter -> filtration).
            // Prefer a regular verb when present, as in orchestration.
            if expanded.is_empty()
                && let Some(prefix) = term.strip_suffix("tration")
            {
                let verb = derived.postings(&format!("{prefix}ter"));
                if verb.iter().any(|p| p.tf(search::NAME) > 0) {
                    return (exact, verb);
                }
            }
            if expanded.is_empty()
                && term.ends_with("tion")
                && !term.ends_with("ation")
                && let Some(base) = term.strip_suffix("ion").filter(|base| base.len() >= 4)
            {
                let mut root = base.to_owned();
                search::canonicalize(&mut root);
                let verb = derived.postings(&root);
                if verb.iter().any(|p| p.tf(search::NAME) > 0) {
                    return (exact, verb);
                }
            }
            (exact, expanded)
        })
        .collect();
    for (term, list) in joined_names(derived, &terms) {
        merge_postings(&mut postings[term].0, &list);
    }
    let mut candidates: Vec<u32> = postings
        .iter()
        .flat_map(|(exact, expanded)| exact.iter().chain(expanded).map(|p| p.node))
        .collect();
    candidates.sort_unstable();
    candidates.dedup();
    candidates.retain(|&node| filter.node(index, node));
    crate::infra::alloc_stats::stage("find-candidates");
    let lowercase = query.trim().to_lowercase();
    // Bare keyword lists can name a whole chain, even without a conjunction.
    let descriptive = terms.len() >= 3
        && !joined_query(query)
        && lowercase.split_whitespace().any(search::is_stopword);
    let raw = lowercase.replace([' ', '_', '-'], "");
    let ascii_query = raw.is_ascii();
    let multi_word = query.split_whitespace().nth(1).is_some();
    let identifiers: HashSet<&str> = if identifier_list(query) {
        query.split_whitespace().map(exact_name_token).collect()
    } else {
        HashSet::new()
    };
    let qualified_query =
        (query.contains('.') || query.contains("::")).then(|| query.trim().replace("::", "."));
    let max_log_rank = derived
        .symbols_iter()
        .map(|symbol| (1.0 + symbol.rank * node_count).ln())
        .fold(0.0f32, f32::max)
        .max(f32::EPSILON);
    // Two expanded words that spell the whole callable together carry
    // stronger evidence than independent mentions in surrounding prose.
    let action_target = match terms.as_slice() {
        [verb, noun] => lexical_root(verb)
            .zip(lexical_root(noun))
            .map(|(action, target)| format!("{action}{target}")),
        _ => None,
    };
    let mut scores = vec![(0.0f32, 0u32); candidates.len()];
    for (exact, expanded) in &postings {
        let idf = |list: &[PostingRecord]| {
            let df = list.len() as f32;
            (1.0 + (node_count - df + 0.5) / (df + 0.5)).ln()
        };
        let alternatives = [
            (exact, idf(exact), 1.0),
            (expanded, idf(expanded), EXPANSION_WEIGHT),
        ];
        let mut cursors = [0usize; 2];
        let mut cached_files = [None; 2];
        let mut cached_paths = [0u8; 2];
        // Candidates and posting lists are both in node order, so each list is traversed once.
        for (&node, entry) in candidates.iter().zip(&mut scores) {
            let length = lengths
                .get(node as usize)
                .map_or([0; FIELDS], |record| record.lengths);
            let mut best = 0.0f32;
            for (alternative, (list, idf, strength)) in alternatives.iter().copied().enumerate() {
                if list.is_empty() {
                    continue;
                }
                let mut tf = [0u8; FIELDS];
                while cursors[alternative] < list.len() && list[cursors[alternative]].node < node {
                    cursors[alternative] += 1;
                }
                if let Some(found) = list
                    .get(cursors[alternative])
                    .filter(|found| found.node == node)
                {
                    for (field, slot) in tf.iter_mut().enumerate() {
                        *slot = found.tf(field);
                    }
                }
                if node < symbol_count
                    && let Some(symbol) = derived.symbol_at(node as usize)
                {
                    let file = symbol.file;
                    // Symbols inherit path evidence; adjacent candidates often share a file.
                    if cached_files[alternative] != Some(file) {
                        let file_node = symbol_count + file;
                        cached_files[alternative] = Some(file);
                        cached_paths[alternative] = posting(list, file_node)
                            .map_or(0, |file_posting| file_posting.tf(search::PATH));
                    }
                    tf[search::PATH] = cached_paths[alternative];
                }
                let mut weighted = 0.0;
                for field in 0..FIELDS {
                    if tf[field] == 0 {
                        continue;
                    }
                    let normalization = 1.0 - B + B * f32::from(length[field]) / averages[field];
                    weighted +=
                        FIELD_WEIGHTS[field] * f32::from(tf[field]) / normalization.max(0.01);
                }
                best = best.max(strength * idf * weighted / (K1 + weighted));
            }
            if best > 0.0 {
                entry.0 += best;
                entry.1 += 1;
            }
        }
    }
    crate::infra::alloc_stats::stage("find-score");
    let mut hits: Vec<Hit> = candidates
        .into_iter()
        .zip(scores)
        .filter(|(_, score)| score.1 > 0)
        .map(|(node, (bm25, matched))| {
            let coverage = matched as f32 / terms.len() as f32;
            let mut score = bm25 * coverage.powf(COORD_EXPONENT);
            let mut rank = 0.0;
            let mut named = false;
            if let Node::Symbol(symbol) = index.node(node) {
                let name = index.string(symbol.name);
                let exact_name = if ascii_query && name.is_ascii() {
                    name.bytes()
                        .filter(|&byte| byte != b'_')
                        .map(|byte| byte.to_ascii_lowercase())
                        .eq(raw.bytes())
                } else {
                    name.to_lowercase().replace('_', "") == raw
                };
                // Explicit identifier lists can name a test and production code
                // together. Keep the name bonus independent of the file role.
                named = !identifiers.is_empty() && identifiers.contains(name);
                let action = symbol.kind().is_callable()
                    && (name.strip_prefix('#').is_some_and(|action| {
                        multi_word && terms.len() > 1 && action.eq_ignore_ascii_case(&terms[0])
                    }) || action_target
                        .as_deref()
                        .is_some_and(|s| name.eq_ignore_ascii_case(s)));
                if exact_name
                    || (multi_word
                        && name
                            .strip_prefix('#')
                            .is_some_and(|full| full.eq_ignore_ascii_case(&raw)))
                {
                    score += EXACT_NAME_BONUS;
                } else if action {
                    score += EXPANSION_WEIGHT * EXACT_NAME_BONUS;
                }
                if let Some(qualified) = &qualified_query
                    && index
                        .qualified(symbol)
                        .replace("::", ".")
                        .ends_with(qualified.as_str())
                {
                    score += EXACT_NAME_BONUS;
                }
                rank = (1.0 + symbol.rank * node_count).ln() / max_log_rank;
            }
            // Popularity alone must not outweigh the words of a descriptive query.
            let lexical = score * index.role_weight(node);
            let popularity = RANK_WEIGHT * rank;
            Hit {
                node,
                score: lexical
                    + if descriptive {
                        popularity.min(lexical)
                    } else {
                        popularity
                    }
                    + if named { EXACT_NAME_BONUS } else { 0.0 },
            }
        })
        .collect();
    if !derived.interface_groups().is_empty() {
        let mut positions: HashMap<u32, usize> = HashMap::new();
        let mut distinct: Vec<Hit> = Vec::with_capacity(hits.len());
        for entry in hits {
            let node = entry.node;
            if derived
                .interface_groups()
                .binary_search_by_key(&node, |pair| pair[0])
                .is_err()
            {
                distinct.push(entry);
                continue;
            }
            let canonical = derived.interface_canonical(node);
            if let Some(&position) = positions.get(&canonical) {
                if entry.score > distinct[position].score {
                    distinct[position] = entry;
                }
            } else {
                positions.insert(canonical, distinct.len());
                distinct.push(entry);
            }
        }
        hits = distinct;
    }
    // The final score floor does not depend on order; discard noise before sorting it.
    if let Some(top) = hits.iter().map(|hit| hit.score).max_by(f32::total_cmp) {
        hits.retain(|hit| hit.score >= top * RELEVANCE_FLOOR);
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| index.path_of(a.node).cmp(index.path_of(b.node)))
            .then_with(|| index.line_of(a.node).cmp(&index.line_of(b.node)))
            .then_with(|| a.node.cmp(&b.node))
    });
    // A file hit below one of its own symbols repeats a path already shown.
    let mut shown_files = std::collections::HashSet::new();
    hits.retain(|hit| {
        let file = index.file_index_of(hit.node);
        let is_file = hit.node >= symbol_count;
        shown_files.insert(file) || !is_file
    });
    complementary_hits(index, filter, query, &terms, &mut hits);
    crate::infra::alloc_stats::stage("find-finalize");
    hits
}

fn lexical_root(term: &str) -> Option<&str> {
    match term {
        "register" => Some("add"),
        "retriev" | "retrieval" => Some("get"),
        // The index already dropped the final e of nouns ending in -ure.
        _ => term
            .strip_prefix("sub")
            .or_else(|| term.strip_suffix("ur"))
            .filter(|root| root.len() >= 4),
    }
}

/// Additional query evidence is weaker than the original term and never changes indexed terms.
fn expanded_term(term: &str, phrase: bool) -> Option<String> {
    if (phrase || matches!(term, "retriev" | "retrieval"))
        && let Some(root) = lexical_root(term)
    {
        return Some(root.to_owned());
    }
    if let Some(root) = term.strip_suffix("ization").filter(|root| root.len() >= 3) {
        return Some(format!("{root}iz"));
    }
    if term.ends_with("ation") && term.len() >= 8 {
        return term.strip_suffix("ion").map(str::to_owned);
    }
    (term.len() >= 4 && term.is_ascii()).then(|| format!("{term}iz"))
}

/// Symbols whose name joins two terms without a mark between them, for each of the two:
/// `reallymarkobject` for `mark objects`. C writes most of its names like this.
fn joined_names(derived: &Derived, terms: &[String]) -> Vec<(usize, Vec<PostingRecord>)> {
    let mut found = Vec::new();
    let usable =
        |term: &String| term.len() >= 4 && term.bytes().all(|byte| byte.is_ascii_lowercase());
    let usable: Vec<(usize, &str)> = terms
        .iter()
        .enumerate()
        .filter(|(_, term)| usable(term))
        .map(|(at, term)| (at, term.as_str()))
        .collect();
    if usable.len() < 2 {
        return found;
    }
    for record in derived.tokens() {
        let token = derived.string(record.token);
        if token.len() < 8 {
            continue;
        }
        for &(left, first) in &usable {
            let Some(place) = token.find(first) else {
                continue;
            };
            let behind = &token[place + first.len()..];
            for &(right, second) in &usable {
                // The rest of the word is shorter than what the terms explain.
                if left != right
                    && behind.starts_with(second)
                    && (first.len() + second.len()) * 2 > token.len()
                {
                    let names: Vec<PostingRecord> = derived
                        .postings(token)
                        .into_iter()
                        .filter(|posting| posting.tf(search::NAME) > 0)
                        .collect();
                    found.push((left, names.clone()));
                    found.push((right, names));
                }
            }
        }
    }
    found
}

/// Adds the nodes of `more` that `list` does not have; both are in node order.
fn merge_postings(list: &mut Vec<PostingRecord>, more: &[PostingRecord]) {
    let known: HashSet<u32> = list.iter().map(|posting| posting.node).collect();
    list.extend(more.iter().filter(|posting| !known.contains(&posting.node)));
    list.sort_unstable_by_key(|posting| posting.node);
}

fn posting(list: &[PostingRecord], node: u32) -> Option<&PostingRecord> {
    list.binary_search_by_key(&node, |posting| posting.node)
        .ok()
        .map(|found| &list[found])
}

/// Renders the best hits that fit the budget in score order; adjacent hits of one file share
/// its path line, so a weak sibling never pushes a stronger hit of another file down.
pub fn render(index: &Index, hits: &[Hit], json: bool, budget: usize) -> String {
    finish_hits(index, Writer::new(json, budget), hits, 0)
}

/// [`render`] without a clear top hit: the edges joining the leading hits come first, because
/// they answer how the parts of a question connect.
fn render_connected(
    index: &Index,
    filter: &Filter,
    hits: &[Hit],
    json: bool,
    budget: usize,
) -> String {
    let leading: Vec<u32> = hits.iter().take(CHAIN_HITS).map(|hit| hit.node).collect();
    let chains = path::chains(index, filter, &leading, MAX_CHAINS);
    crate::infra::alloc_stats::stage("answer-chains");
    let mut writer = Writer::new(json, budget);
    for (start, links) in &chains {
        path::write_chain(index, &mut writer, *start, links);
    }
    finish_hits(index, writer, hits, 0)
}

/// Every hit that fits, in rank order: the leading ones with their signature, the others by
/// location and name, because more required facts per answer beat more fields per hit.
fn finish_hits(index: &Index, mut writer: Writer, hits: &[Hit], start: usize) -> String {
    if writer.is_full() {
        writer.skip(hits.len() - start);
        return writer.finish();
    }
    let mut shown = start;
    while shown < hits.len().min(DETAILED_HITS) {
        let before = writer.snapshot();
        let score = writer.is_json().then_some(hits[shown].score);
        if !index.write_symbol(&mut writer, hits[shown].node, score) {
            writer.restore(before);
            break;
        }
        shown += 1;
    }
    let names = hits[shown..].iter().map(|hit| {
        let path = index.path_of(hit.node);
        (path, index.name_line(hit.node))
    });
    shown += if writer.is_json() {
        writer.locators(names.map(|(path, name)| match name {
            Some((line, name)) => format!("{path}:{line} {name}"),
            None => path.to_owned(),
        }))
    } else {
        names
            .take_while(|(path, name)| {
                let before = writer.snapshot();
                let written = match name {
                    Some((line, name)) => writer.item(Some(path), &format!("{line} {name}"), &[]),
                    None => writer.file(path, &[]),
                };
                if !written {
                    writer.restore(before);
                }
                written
            })
            .count()
    };
    writer.skip(hits.len() - shown);
    writer.finish()
}

/// Lines of a TypeScript file up to which `find` parses it for local names beside other hits.
const LOCAL_LINES: u32 = 8_000;

/// [`render`] with the first answer: the top hit's source and neighbours follow its line, so
/// an agent can conclude without a second call (about 20,000 tokens of re-sent context).
pub fn render_answer(
    index: &Index,
    filter: &Filter,
    root: &Path,
    hits: &[Hit],
    query: &str,
    json: bool,
    budget: usize,
) -> String {
    let mut probe = Writer::new(json, budget);
    probe.read_sources(root);
    if !hits.is_empty() && exact_symbol_name(query).is_none() {
        evidence::write_bundles(index, filter, &mut probe, query, hits);
    }
    if probe.is_full() {
        probe.skip(hits.len());
        return probe.finish();
    }
    let name = query.trim();
    let mut clipped = false;
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
        && filter.kinds.is_empty()
    {
        let held = probe.reserve(if hits.is_empty() {
            0
        } else {
            probe.remaining() / 2
        });
        let mut files = index
            .derived
            .postings(&format!("{}{name}", search::LOCAL_PREFIX));
        files.retain(|posting| {
            matches!(index.node(posting.node), Node::File(file)
            if file.file_type() == Some(FileType::TypeScript) && filter.file(index, file))
        });
        files.sort_by_key(|posting| {
            index.file_of(posting.node).role() == crate::domain::role::Role::Test
        });
        for posting in files {
            // One name inside a huge file is not worth its whole parse beside other hits.
            if !hits.is_empty() && index.file_of(posting.node).lines > LOCAL_LINES {
                clipped = true;
                continue;
            }
            super::local::named(&mut probe, index.path_of(posting.node), name);
            if probe.is_full() {
                clipped = true;
                break;
            }
        }
        probe.release(held);
    }
    let mut reply = if clipped {
        probe.finish_unquantified()
    } else {
        probe.finish()
    };
    crate::infra::alloc_stats::stage("answer-probe");
    let body = render_answer_body(
        index,
        filter,
        root,
        hits,
        query,
        json,
        budget.saturating_sub(reply.len().div_ceil(super::output::BYTES_PER_TOKEN)),
    );
    reply.push_str(&body);
    reply
}

fn render_answer_body(
    index: &Index,
    filter: &Filter,
    root: &Path,
    hits: &[Hit],
    query: &str,
    json: bool,
    budget: usize,
) -> String {
    let Some(first) = hits.first() else {
        return render(index, hits, json, budget);
    };
    // An excerpt for a single dominant hit can consume all the space for its partner.
    if identifier_list(query)
        || paired_request(query)
        || hits
            .iter()
            .skip(1)
            .take(3)
            .any(|second| first.score < second.score * DOMINANCE)
    {
        return render_connected(index, filter, hits, json, budget);
    }
    let lines = excerpt(index, root, first.node, query);
    let mut writer = Writer::new(json, budget);
    if !index.write_symbol(&mut writer, first.node, json.then_some(first.score)) {
        return render(index, hits, json, budget);
    }
    // The details of one hit never hide that there are others.
    let held = writer.reserve(if json {
        let named = index.name_line(first.node).is_some_and(|(_, name)| {
            query
                .split_whitespace()
                .any(|word| exact_name_token(word).eq_ignore_ascii_case(&name))
        });
        let space = if !named && query.split_whitespace().nth(2).is_some() {
            writer.remaining() / 2
        } else {
            0
        };
        next_hits_bytes(index, hits, space)
    } else {
        0
    });
    writer.with_details(|writer| {
        write_excerpt(writer, &lines);
        show::neighbours(index, filter, writer, first.node, NEIGHBOURS);
        show::verification(index, filter, writer, first.node, TESTS, CARD_INDENT);
        super::write_copies(index, filter, root, writer, &[first.node], CARD_INDENT);
    });
    writer.release(held);
    crate::infra::alloc_stats::stage("answer-body-search");
    finish_hits(index, writer, hits, 1)
}

/// Bytes that the hits behind the first one take as JSON locators.
fn next_hits_bytes(index: &Index, hits: &[Hit], space: usize) -> usize {
    // `{"t":"hits","hits":[]}`, then `"path:line name",` for each.
    const RECORD: usize = 24;
    const LOCATOR: usize = 12;
    let mut names = hits.iter().skip(1).map(|hit| {
        let name = index.name_line(hit.node).map_or(0, |(_, name)| name.len());
        LOCATOR + index.path_of(hit.node).len() + name
    });
    let minimum = RECORD + names.by_ref().take(4).sum::<usize>();
    if space <= minimum {
        return minimum;
    }
    space.min(minimum + names.take(12).sum::<usize>())
}

/// The excerpt, one line each; JSON joins adjacent source lines in one record.
fn write_excerpt(writer: &mut Writer, lines: &[(Option<u32>, String)]) {
    let adjacent = |left: &(Option<u32>, String), right: &(Option<u32>, String)| {
        left.0.is_some() && left.0.map(|line| line + 1) == right.0
    };
    let json = writer.is_json();
    for run in lines.chunk_by(|left, right| json && adjacent(left, right)) {
        let Some((line, first)) = run.first() else {
            continue;
        };
        let shown = match line {
            Some(line) => format!("    {line} {first}"),
            None => format!("    {first}"),
        };
        let texts: Vec<&str> = run.iter().map(|(_, text)| text.as_str()).collect();
        writer.line(
            &shown,
            &[
                ("t", Value::Str("source")),
                ("line", Value::Int(u64::from(line.unwrap_or(0)))),
                ("text", Value::Str(&texts.join("\n"))),
            ],
        );
    }
}

/// Lines of a symbol's body worth reading: all of a short one, otherwise its start and the lines
/// naming a query word; the last entry counts what stayed out.
fn excerpt(index: &Index, root: &Path, node: u32, query: &str) -> Vec<(Option<u32>, String)> {
    let Node::Symbol(symbol) = index.node(node) else {
        return Vec::new();
    };
    // Lines of a PDF or an office document are pages, paragraphs or sheets of a binary file.
    let binary = index
        .file_of(node)
        .file_type()
        .is_some_and(FileType::is_binary_document);
    if binary || symbol.end_line <= symbol.line {
        return Vec::new();
    }
    let Ok(content) = read_source(&root.join(index.path_of(node))) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&content);
    let words: Vec<String> = query
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.len() >= 3)
        .map(str::to_lowercase)
        .collect();
    let body: Vec<(u32, &str)> = text
        .lines()
        .enumerate()
        .map(|(index, line)| (index as u32 + 1, line))
        .skip(symbol.line as usize)
        .take((symbol.end_line - symbol.line) as usize)
        .filter(|(_, line)| !line.trim().is_empty())
        .collect();
    let chosen: Vec<&(u32, &str)> = if body.len() <= EXCERPT_LINES {
        body.iter().collect()
    } else {
        let start = EXCERPT_LINES / 2;
        let named = body[start..].iter().filter(|(_, line)| {
            let line = line.to_lowercase();
            words.iter().any(|word| line.contains(word.as_str()))
        });
        let mut selected: Vec<_> = body[..start]
            .iter()
            .chain(named.take(EXCERPT_LINES - start))
            .collect();
        if selected.len() == start
            && let Some(choice) = body[start..].windows(3).find(|lines| {
                lines[1].1.trim_start().starts_with("? ")
                    && lines[2].1.trim_start().starts_with(": ")
            })
        {
            selected.extend(choice);
        }
        selected
    };
    let mut lines: Vec<(Option<u32>, String)> = chosen
        .iter()
        .map(|(line, code)| (Some(*line), clip(code.trim_end())))
        .collect();
    if body.len() > chosen.len() {
        lines.push((None, format!("+{} lines", body.len() - chosen.len())));
    }
    lines
}

fn clip(line: &str) -> String {
    if line.chars().count() <= EXCERPT_WIDTH {
        return line.to_owned();
    }
    let mut clipped: String = line.chars().take(EXCERPT_WIDTH).collect();
    clipped.push('…');
    clipped
}
