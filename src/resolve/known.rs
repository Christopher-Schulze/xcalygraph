//! Answers that hold for the file in work: each question is followed once.

use super::{HashMap, TYPING_DEPTH, TYPING_LIMIT_HITS};
use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::thread::LocalKey;

/// Questions with their answers; kept per thread, as one thread resolves a whole file.
pub(super) struct Known<K, V> {
    answers: HashMap<K, V>,
    /// Answers that met the depth limit, by the depth of the question: they hold there and until the
    /// outermost question is answered, after which more is known. Without them a value that several
    /// ways lead to would be followed again on each of them, level by level.
    limited: HashMap<(K, u32), V>,
    /// The questions in work, outermost first.
    open: Vec<K>,
    /// The outermost question that a circle led back to since the innermost one started.
    circle: Option<usize>,
}

impl<K, V> Default for Known<K, V> {
    fn default() -> Self {
        Self {
            answers: HashMap::default(),
            limited: HashMap::default(),
            open: Vec::new(),
            circle: None,
        }
    }
}

/// Forgets what the previous file asked.
pub(super) fn clear<K, V>(known: &'static LocalKey<RefCell<Known<K, V>>>) {
    known.with_borrow_mut(|known| {
        known.answers.clear();
        known.limited.clear();
    });
}

thread_local! {
    /// How often a question led back to one in work.
    static CIRCLES: Cell<u32> = const { Cell::new(0) };
}

/// Answers to questions about a text at a place: file, scope and the hash of the text.
pub(super) type Texts<V> = HashMap<(u32, u32, u64), (Box<str>, V)>;

/// Follows a question about `text` once. An answer that met a depth limit or a question in work
/// holds only where it stands and is not kept.
pub(super) fn text_remembered<V: Clone>(
    known: &'static LocalKey<RefCell<Texts<V>>>,
    (file, scope): (u32, u32),
    text: &str,
    follow: impl FnOnce() -> V,
) -> V {
    let mut hasher = crate::domain::hash::FxHasher::default();
    std::hash::Hasher::write(&mut hasher, text.as_bytes());
    let question = (file, scope, std::hash::Hasher::finish(&hasher));
    let ready = known.with_borrow(|known| {
        let (asked, answer) = known.get(&question)?;
        (**asked == *text).then(|| answer.clone())
    });
    if let Some(answer) = ready {
        return answer;
    }
    let before = (TYPING_LIMIT_HITS.get(), CIRCLES.get());
    let answer = follow();
    if before == (TYPING_LIMIT_HITS.get(), CIRCLES.get()) {
        known.with_borrow_mut(|known| known.insert(question, (text.into(), answer.clone())));
    }
    answer
}

/// What the declaration of a symbol says, for all files that one thread resolves of an index.
pub(super) struct Declared<V> {
    index: u64,
    answers: HashMap<u32, V>,
}

impl<V> Default for Declared<V> {
    fn default() -> Self {
        Self {
            index: 0,
            answers: HashMap::default(),
        }
    }
}

/// Reads something out of the declaration of a symbol once per thread and index.
pub(super) fn declared<V: Copy>(
    known: &'static LocalKey<RefCell<Declared<V>>>,
    index: u64,
    symbol: u32,
    read: impl FnOnce() -> V,
) -> V {
    let ready = known.with_borrow_mut(|known| {
        if known.index != index {
            known.index = index;
            known.answers.clear();
        }
        known.answers.get(&symbol).copied()
    });
    ready.unwrap_or_else(|| {
        let answer = read();
        known.with_borrow_mut(|known| known.answers.insert(symbol, answer));
        answer
    })
}

/// Follows a question once. A way back to a question in work leads nowhere, and what it answers
/// holds only inside that question; an answer that met a depth limit holds at that depth, for the same outermost question.
pub(super) fn remembered<K: Copy + Eq + Hash, V: Clone>(
    known: &'static LocalKey<RefCell<Known<K, V>>>,
    question: K,
    nowhere: impl FnOnce() -> V,
    follow: impl FnOnce() -> V,
) -> V {
    enum Ready<V> {
        Answer(V),
        Limited(V),
        Circle,
        Open(usize, Option<usize>),
    }
    let depth = TYPING_DEPTH.get();
    let ready = known.with_borrow_mut(|known| {
        if let Some(answer) = known.answers.get(&question) {
            return Ready::Answer(answer.clone());
        }
        if let Some(answer) = known.limited.get(&(question, depth)) {
            return Ready::Limited(answer.clone());
        }
        if let Some(at) = known.open.iter().position(|open| *open == question) {
            known.circle = Some(known.circle.map_or(at, |outer| outer.min(at)));
            CIRCLES.set(CIRCLES.get().wrapping_add(1));
            return Ready::Circle;
        }
        if known.open.is_empty() {
            known.limited.clear();
        }
        known.open.push(question);
        Ready::Open(known.open.len() - 1, known.circle.take())
    });
    let (at, outer) = match ready {
        Ready::Answer(answer) => return answer,
        Ready::Limited(answer) => {
            TYPING_LIMIT_HITS.set(TYPING_LIMIT_HITS.get().wrapping_add(1));
            return answer;
        }
        Ready::Circle => return nowhere(),
        Ready::Open(at, outer) => (at, outer),
    };
    let hits = TYPING_LIMIT_HITS.get();
    let answer = follow();
    known.with_borrow_mut(|known| {
        known.open.pop();
        let inner = known.circle.filter(|&circle| circle < at);
        if inner.is_none() {
            if hits == TYPING_LIMIT_HITS.get() {
                known.answers.insert(question, answer.clone());
            } else {
                known.limited.insert((question, depth), answer.clone());
            }
        }
        known.circle = match (inner, outer) {
            (Some(inner), Some(outer)) => Some(inner.min(outer)),
            (inner, outer) => inner.or(outer),
        };
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static KNOWN: RefCell<Texts<u32>> = RefCell::default();
    }

    #[test]
    fn an_answer_cut_off_by_a_limit_is_followed_again() {
        let followed = Cell::new(0);
        let ask = |scope, text, met: &'static LocalKey<Cell<u32>>, limited: bool| {
            text_remembered(&KNOWN, (0, scope), text, || {
                if limited {
                    met.set(met.get().wrapping_add(1));
                }
                followed.set(followed.get() + 1);
                followed.get()
            })
        };
        assert_eq!(ask(1, "Disk", &TYPING_LIMIT_HITS, true), 1);
        assert_eq!(ask(1, "Disk", &CIRCLES, true), 2);
        assert_eq!(ask(1, "Disk", &CIRCLES, false), 3);
        assert_eq!(ask(1, "Disk", &CIRCLES, false), 3, "a full answer is kept");
        assert_eq!(ask(2, "Disk", &CIRCLES, false), 4, "each scope asks itself");
        assert_eq!(ask(1, "Tape", &CIRCLES, false), 5);
    }
}
