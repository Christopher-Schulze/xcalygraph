//! Conditions of the C preprocessor and of C#, which cut through statements and declarations.

/// The source with only the first branch of every condition (the second one of `#if 0`) and
/// without the lines of the conditions, at the same length, and the bytes of code left out.
/// `None` without a condition that has two branches, or with `any` without a condition.
pub(super) fn first_branches(source: &[u8], any: bool) -> Option<(Vec<u8>, usize)> {
    let mut out = source.to_vec();
    // Per open condition: whether its lines are read now, and whether a branch was read.
    let mut open: Vec<(bool, bool)> = Vec::new();
    let mut dropped = 0;
    let mut found = false;
    let mut start = 0;
    while start < source.len() {
        let mut end = start;
        // `#if A && \\` goes on in the next line.
        loop {
            end = memchr::memchr(b'\n', &source[end..]).map_or(source.len(), |at| end + at + 1);
            if end >= source.len() || !source[start..end].trim_ascii_end().ends_with(b"\\") {
                break;
            }
        }
        let line = source[start..end].trim_ascii();
        let word = line
            .strip_prefix(b"#")
            .map(<[u8]>::trim_ascii_start)
            .unwrap_or_default();
        let condition = if word.starts_with(b"if") {
            let never = word
                .strip_prefix(b"if")
                .is_some_and(|rest| rest.trim_ascii() == b"0");
            open.push((!never, !never));
            found |= any;
            true
        } else if word.starts_with(b"el") {
            if let Some((read, done)) = open.last_mut() {
                *read = !*done;
                *done = true;
                found = true;
            }
            true
        } else if word.starts_with(b"endif") {
            open.pop();
            true
        } else {
            false
        };
        let left_out = open.iter().any(|&(read, _)| !read);
        if condition || left_out {
            if !condition {
                dropped += line.len();
            }
            for byte in &mut out[start..end] {
                if *byte != b'\n' {
                    *byte = b' ';
                }
            }
        }
        start = end;
    }
    found.then_some((out, dropped))
}
