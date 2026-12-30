use std::marker::PhantomData;
mod kinds {
    macro_rules! kind { ($n:tt) => { pub struct $n(()); }; }
    kind!(Cold);
    kind!(Warm);
}
use kinds::*;
pub struct Oven<S> { s: PhantomData<S> }
impl<S> Oven<S> {
    fn wrap() -> Self { loop {} }
}
impl Oven<Cold> {
    pub fn new() -> Self { Oven::wrap() }
    pub fn check(&self) {}
    pub fn heat(self) -> Oven<Warm> {
        self.check();
        Oven::wrap()
    }
}
impl Oven<Warm> {
    pub fn check(&self) {}
    pub fn heat(self) -> Oven<Cold> {
        self.check();
        Oven::wrap()
    }
}
fn cook() {
    let oven = Oven::new();
    oven.check();
    let oven = oven.heat();
    oven.check();
    let oven = oven.heat();
    oven.check();
}
fn open<S>(oven: Oven<S>) {
    oven.check();
}
