//! Answers that hold for the file in work: each question is followed once.

use super::{HashMap, TYPING_LIMIT_HITS};
use std::cell::RefCell;
use std::hash::Hash;
use std::thread::LocalKey;

/// Questions with their answers; kept per thread, as one thread resolves a whole file.
pub(super) struct Known<K, V> {
    answers: HashMap<K, V>,
    /// The questions in work, outermost first.
    open: Vec<K>,
    /// The outermost question that a circle led back to since the innermost one started.
    circle: Option<usize>,
}

impl<K, V> Default for Known<K, V> {
    fn default() -> Self {
        Self {
            answers: HashMap::default(),
            open: Vec::new(),
            circle: None,
        }
    }
}

/// Forgets what the previous file asked.
pub(super) fn clear<K, V>(known: &'static LocalKey<RefCell<Known<K, V>>>) {
    known.with_borrow_mut(|known| known.answers.clear());
}

/// Follows a question once. A way back to a question in work leads nowhere, and what it answers
/// holds only inside that question; an answer that met a depth limit holds only where it stands.
pub(super) fn remembered<K: Copy + Eq + Hash, V: Clone>(
    known: &'static LocalKey<RefCell<Known<K, V>>>,
    question: K,
    nowhere: impl FnOnce() -> V,
    follow: impl FnOnce() -> V,
) -> V {
    enum Ready<V> {
        Answer(V),
        Circle,
        Open(usize, Option<usize>),
    }
    let ready = known.with_borrow_mut(|known| {
        if let Some(answer) = known.answers.get(&question) {
            return Ready::Answer(answer.clone());
        }
        if let Some(at) = known.open.iter().position(|open| *open == question) {
            known.circle = Some(known.circle.map_or(at, |outer| outer.min(at)));
            return Ready::Circle;
        }
        known.open.push(question);
        Ready::Open(known.open.len() - 1, known.circle.take())
    });
    let (at, outer) = match ready {
        Ready::Answer(answer) => return answer,
        Ready::Circle => return nowhere(),
        Ready::Open(at, outer) => (at, outer),
    };
    let hits = TYPING_LIMIT_HITS.get();
    let answer = follow();
    known.with_borrow_mut(|known| {
        known.open.pop();
        let inner = known.circle.filter(|&circle| circle < at);
        if inner.is_none() && hits == TYPING_LIMIT_HITS.get() {
            known.answers.insert(question, answer.clone());
        }
        known.circle = match (inner, outer) {
            (Some(inner), Some(outer)) => Some(inner.min(outer)),
            (inner, outer) => inner.or(outer),
        };
    });
    answer
}
