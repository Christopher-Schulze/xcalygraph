//! The search index after an edit that keeps every surface: node numbers stay, and only the nodes
//! of the changed files and the symbols whose users changed have other words. Their postings are
//! replaced; every other list is copied as bytes. The result equals a full build bit for bit.

use super::{
    ChunkBuilder, Derived, EdgeRecord, Encoder, FIELDS, Graph, LengthRecord, PostingRecord,
    SearchIndex, averages, section, tokenize_file, tokenize_symbol, used_by_names,
};
use crate::domain::search;
use crate::infra::store::codec::Decoder;
use rayon::prelude::*;

/// The previous image and the files whose content changed, in the order of `records`.
pub struct Reuse<'a> {
    pub old: &'a Derived,
    pub changed: Vec<u32>,
}

/// Old tokens per parallel piece.
const PIECE: usize = 1024;

/// `None` when the images do not number the same nodes, a section is damaged or so much changed
/// that a full build costs less.
pub(super) fn patched<'a>(
    graph: &Graph,
    old: &'a Derived,
    changed: &[u32],
    (offsets, forward): (&[u32], &[EdgeRecord]),
) -> Option<SearchIndex<'a>> {
    let symbols = graph.symbols.len();
    let nodes = graph.node_count();
    if old.symbol_count() != symbols
        || old.files().len() != graph.files.len()
        || old.lengths().len() != nodes
        || !old.verify_search_sections()
    {
        return None;
    }
    let mut dirty = vec![false; nodes];
    for &file in changed {
        let record = &graph.files[file as usize];
        dirty[symbols + file as usize] = true;
        let first = record.first_symbol as usize;
        dirty[first..first + record.symbol_count as usize].fill(true);
    }
    // A symbol is also found by the names of its users: compare the uses of every node.
    let moved: Vec<u32> = (0..nodes)
        .into_par_iter()
        .with_min_len(4096)
        .flat_map_iter(|source| {
            let new = &forward[offsets[source] as usize..offsets[source + 1] as usize];
            let before = old.outgoing(source as u32);
            let same = new.len() == before.len()
                && new
                    .iter()
                    .zip(before)
                    .all(|(a, b)| a.node == b.node && a.kind == b.kind);
            let ends = if same {
                (&[][..], &[][..])
            } else {
                (new, before)
            };
            ends.0.iter().chain(ends.1).map(|edge| edge.node)
        })
        .collect();
    for node in moved {
        if (node as usize) < symbols {
            dirty[node as usize] = true;
        }
    }
    if dirty.iter().filter(|dirty| **dirty).count() > nodes / 4 {
        return None;
    }
    let used_by = used_by_names(graph, |target| dirty[target]);
    let mut lengths = old.lengths().to_vec();
    let mut builder = ChunkBuilder::default();
    for node in (0..nodes).filter(|&node| dirty[node]) {
        let mut record = LengthRecord {
            lengths: [0; FIELDS],
        };
        if node < symbols {
            let symbol = &graph.symbols[node];
            tokenize_symbol(
                symbol,
                &used_by[node],
                node as u32,
                &mut builder,
                &mut record,
            );
            record.lengths[search::PATH] =
                lengths[symbols + symbol.file as usize].lengths[search::PATH];
        } else {
            tokenize_file(
                &graph.files[node - symbols],
                node as u32,
                &mut builder,
                &mut record,
            );
        }
        lengths[node] = record;
    }
    let chunk = builder.tokens.finish();
    let mut added: Vec<(&'static str, usize)> = chunk
        .tokens
        .iter()
        .enumerate()
        .map(|(at, (name, _))| (name.as_str(), at))
        .collect();
    added.sort_unstable();
    let tokens = old.tokens();
    let postings = old.container.section(section::POSTINGS);
    let name = |at: usize| old.string(tokens[at].token);
    let pieces: Vec<Option<Piece<'a>>> = (0..tokens.len().div_ceil(PIECE).max(1))
        .into_par_iter()
        .map(|piece| {
            let (from, to) = (piece * PIECE, ((piece + 1) * PIECE).min(tokens.len()));
            // New words belong to the piece that covers their place in the order.
            let low = if piece == 0 {
                0
            } else {
                added.partition_point(|(word, _)| *word < name(from))
            };
            let high = if to == tokens.len() {
                added.len()
            } else {
                added.partition_point(|(word, _)| *word < name(to))
            };
            let mut fresh = added[low..high].iter().peekable();
            let mut out = Piece::default();
            for at in from..to {
                let word = name(at);
                while let Some((other, token)) = fresh.next_if(|(other, _)| *other < word) {
                    out.encode(other, chunk.postings(*token).iter().copied());
                }
                let start = tokens[at].start as usize;
                let end = tokens
                    .get(at + 1)
                    .map_or(postings.len(), |next| next.start as usize);
                let bytes = postings.get(start..end)?;
                let added = fresh.next_if(|(other, _)| *other == word);
                out.replace(
                    word,
                    (bytes, tokens[at].count),
                    &dirty,
                    added.map_or(&[], |(_, token)| chunk.postings(*token)),
                )?;
            }
            for (other, token) in fresh {
                out.encode(other, chunk.postings(*token).iter().copied());
            }
            Some(out)
        })
        .collect();
    let pieces: Vec<Piece<'a>> = pieces.into_iter().collect::<Option<_>>()?;
    let mut all = Vec::with_capacity(pieces.iter().map(|piece| piece.tokens.len()).sum());
    let mut bytes = Vec::with_capacity(pieces.iter().map(|piece| piece.encoder.bytes.len()).sum());
    for piece in pieces {
        let base = bytes.len() as u32;
        let tokens = piece.tokens.into_iter();
        all.extend(tokens.map(|(word, start, count)| (word, base + start, count)));
        bytes.extend_from_slice(&piece.encoder.bytes);
    }
    Some(SearchIndex {
        tokens: all,
        postings: bytes,
        averages: averages(&lengths),
        lengths,
    })
}

/// A run of tokens with starts relative to its own bytes.
#[derive(Default)]
struct Piece<'a> {
    tokens: Vec<(&'a str, u32, u32)>,
    encoder: Encoder,
    kept: Vec<PostingRecord>,
}

impl<'a> Piece<'a> {
    fn encode(&mut self, word: &'a str, list: impl Iterator<Item = PostingRecord>) {
        let start = self.encoder.bytes.len() as u32;
        let mut count = 0;
        let mut previous = 0;
        for posting in list {
            super::encode_posting(&mut self.encoder, posting, previous);
            previous = posting.node;
            count += 1;
        }
        if count > 0 {
            self.tokens.push((word, start, count));
        }
    }

    /// The old list without the dirty nodes, joined with their new postings.
    fn replace(
        &mut self,
        word: &'a str,
        (bytes, count): (&[u8], u32),
        dirty: &[bool],
        added: &[PostingRecord],
    ) -> Option<()> {
        let mut decoder = Decoder::new(bytes);
        let mut node = 0u32;
        let mut stale = false;
        for _ in 0..count {
            node = node.wrapping_add(decoder.var_u32().ok()?);
            decoder.var_u32().ok()?;
            stale |= *dirty.get(node as usize)?;
        }
        if !stale && added.is_empty() {
            let start = self.encoder.bytes.len() as u32;
            self.encoder.bytes.extend_from_slice(bytes);
            self.tokens.push((word, start, count));
            return Some(());
        }
        let mut decoder = Decoder::new(bytes);
        let mut kept = std::mem::take(&mut self.kept);
        kept.clear();
        let mut node = 0u32;
        let mut added = added.iter().copied().peekable();
        for _ in 0..count {
            node = node.wrapping_add(decoder.var_u32().ok()?);
            let packed = decoder.var_u32().ok()?.rotate_right(4);
            while let Some(posting) = added.next_if(|posting| posting.node < node) {
                kept.push(posting);
            }
            if !dirty[node as usize] {
                kept.push(PostingRecord { node, packed });
            }
        }
        kept.extend(added);
        self.encode(word, kept.iter().copied());
        self.kept = kept;
        Some(())
    }
}
