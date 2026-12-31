use crate::{Matcher, Captures};
pub fn w1<M, F>(matcher: M, bytes: &[u8], range: std::ops::Range<usize>, caps: &mut M::Captures, mut append: F) -> Result<(), String>
where
    M: Matcher,
    F: FnMut(&M::Captures, &mut Vec<u8>) -> bool,
{
    let mut last_match = range.start;
    matcher.each(caps, |caps| {
        let m = caps.get(0).unwrap(); //= cget
        if m >= range.end { return false; }
        append(caps, &mut vec![])
    });
    Ok(())
}
