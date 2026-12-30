use std::collections::HashMap;
pub trait Chars { fn is_alpha(self) -> bool; fn is_digit2(self) -> bool; fn both(self) -> bool; }
impl Chars for u8 {
    fn is_alpha(self) -> bool { true }
    fn is_digit2(self) -> bool { true }
    fn both(self) -> bool {
        self.is_alpha() && self.is_digit2()
    }
}
impl Chars for char {
    fn is_alpha(self) -> bool { true }
    fn is_digit2(self) -> bool { true }
    fn both(self) -> bool {
        self.is_alpha()
    }
}
pub trait Input { type Item; fn split<P: Fn(Self::Item) -> bool>(&self, p: P) -> Self; fn take_it(&self, n: usize) -> Self; }
impl<'a> Input for &'a str {
    type Item = char;
    fn split<P: Fn(char) -> bool>(&self, p: P) -> Self {
        self.take_it(1)
    }
    fn take_it(&self, n: usize) -> Self { self }
}
impl<'a> Input for &'a [u8] {
    type Item = u8;
    fn split<P: Fn(u8) -> bool>(&self, p: P) -> Self {
        self.take_it(1)
    }
    fn take_it(&self, n: usize) -> Self { self }
}
pub fn alpha<T: Input>(input: T) -> T where <T as Input>::Item: Chars {
    input.split(|item| !item.is_alpha())
}
pub fn alpha2<T>(input: T) -> T where T: Input, T::Item: Chars {
    input.split(|item| item.is_alpha())
}
pub trait Bytes { fn as_b(&self) -> &[u8];
    fn trim_start2(&self) -> &[u8] { self.as_b() }
    fn trim_end2(&self) -> &[u8] { self.as_b() }
    fn trim2(&self) -> &[u8] {
        self.trim_start2().trim_end2()
    }
}
impl Bytes for [u8] { fn as_b(&self) -> &[u8] { self } }
pub fn free(x: &str) -> &[u8] { x.as_bytes() }
fn on_free() {
    free("a").trim2();
}
pub struct Key;
impl Key { fn clear(&mut self) {} }
pub struct Item2;
impl Item2 { fn low(&self) {} }
type Pairs = indexmap::IndexMap<Key, Item2>;
pub struct Table { items: Pairs }
impl Table {
    fn all(&mut self) {
        for (key, value) in self.items.iter_mut() {
            key.clear();
            value.low();
        }
    }
    fn some(&mut self) {
        if let Some((_, key, value)) = self.items.get_full_mut("a") {
            value.low();
        }
    }
}
pub trait Bound { fn min_value() -> Self; fn up(self) -> Self; }
impl Bound for char { fn min_value() -> Self { 'a' }
    fn up(self) -> Self { self } }
pub trait Interval { type B: Bound; fn lower(&self) -> Self::B; }
pub struct Set<I> { ranges: Vec<I> }
impl<I: Interval> Set<I> {
    fn negate(&mut self) {
        let min = I::B::min_value();
        let u = self.ranges[0].lower().up();
    }
}
