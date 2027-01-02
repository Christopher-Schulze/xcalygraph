//! Match punctuation in the reader's declared order, including overlapping operators.

/// Each ASCII byte starts a chain of one-based indices. Zero ends the chain.
/// The tables are built at compile time from the language's spelling list.
pub(super) struct Operators {
    names: &'static [&'static str],
    heads: [u8; 128],
    next: [u8; 64],
}

impl Operators {
    /// Up to 64 nonempty spellings with ASCII initials. Construct in a static
    /// so an out-of-range entry fails the build.
    pub(super) const fn new(names: &'static [&'static str]) -> Self {
        let mut heads = [0; 128];
        let mut next = [0; 64];
        let mut i = names.len();
        // Prepend in reverse to preserve priority, even for interleaved initials.
        while i != 0 {
            i -= 1;
            let head = names[i].as_bytes()[0] as usize;
            next[i] = heads[head];
            heads[head] = (i + 1) as u8;
        }
        Self { names, heads, next }
    }

    pub(super) fn first(&self, source: &[u8]) -> Option<&'static str> {
        let mut candidate = *self.heads.get(*source.first()? as usize)?;
        while candidate != 0 {
            let index = usize::from(candidate - 1);
            let name = self.names[index];
            if source.starts_with(name.as_bytes()) {
                return Some(name);
            }
            candidate = self.next[index];
        }
        None
    }
}

#[test]
fn priority_and_truncated_operators() -> std::io::Result<()> {
    static SIGNS: Operators = Operators::new(&["<<=", "=>", "<=", "==", "<<", "<", "=", "==>"]);
    for (text, expected) in [
        ("", None),
        ("≠", None),
        (">", None),
        ("<", Some("<")),
        ("<<", Some("<<")),
        ("<<=x", Some("<<=")),
        ("<=x", Some("<=")),
        ("=>", Some("=>")),
        ("==>", Some("==")),
        ("=", Some("=")),
    ] {
        assert_eq!(SIGNS.first(text.as_bytes()), expected, "{text}");
    }
    Ok(())
}
