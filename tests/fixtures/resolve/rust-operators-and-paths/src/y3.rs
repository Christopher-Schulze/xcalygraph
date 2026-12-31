use crate::walk::Glob;
pub fn u1<I, G>(globs: I) where I: IntoIterator<Item = G>, G: AsRef<Glob> { for p in globs.into_iter() { p.as_ref().regex(); } } //= gregex
pub fn u2<I: IntoIterator<Item = Glob>>(globs: I) { for (i, p) in globs.into_iter().enumerate() { p.regex(); } } //= gregex
pub fn u3<I, G>(globs: I) where I: IntoIterator<Item = G>, G: AsRef<Glob> { for p in globs { let p = p.as_ref(); p.regex(); } } //= gregex
pub fn u4<G: AsRef<Glob>>(g: G) { g.as_ref().regex(); } //= gregex
pub fn u5<G>(g: G) where G: AsRef<Glob> { let p = g.as_ref(); p.regex(); } //= gregex
