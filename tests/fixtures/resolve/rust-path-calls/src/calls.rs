use std::fmt::{self, Display};
use crate::base::{Date, Parts};
pub trait Sealed { fn find(&self, n: u8) -> bool; }
pub struct Name;
pub struct Text;
impl Sealed for Name { fn find(&self, n: u8) -> bool { true } }
impl Sealed for Text { fn find(&self, n: u8) -> bool { true } }
impl<'a> Sealed for &'a str { fn find(&self, n: u8) -> bool { true } }
impl Name { fn text(&self) -> Text { Text } fn as_str(&self) -> &str { "" } }
fn ufcs(name: &Name, text: Text) {
    Sealed::find(name, 1);
}
fn ufcs2(name: &Name) {
    Sealed::find(&name.text(), 1);
}
fn ufcs3(name: &Name) {
    Sealed::find(&name.as_str(), 1);
}
fn ufcs4(name: &Name) {
    <Name as Sealed>::find(name, 1);
}
fn ufcs5(name: &Name) {
    Name::find(name, 1);
}
fn ufcs6<S: Sealed>(s: &S) {
    S::find(s, 1);
}
pub trait Read { fn failed(&mut self); fn pos(&self) -> u8; }
pub struct Slice;
impl Read for Slice { fn failed(&mut self) {}
    fn pos(&self) -> u8 { 1 } }
impl<'a, R> Read for &'a mut R where R: Read {
    fn failed(&mut self) {
        R::failed(self)
    }
    fn pos(&self) -> u8 { 1 }
}
struct Holder { err: Box<Inner> }
struct Inner;
impl Display for Inner { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }
impl Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&*self.err, f)
    }
}
enum Any { One(Inner), Two(Holder), Three(u8) }
impl fmt::Debug for Any {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Any::One(one) => Display::fmt(one, f),
            _ => Ok(()),
        }
    }
}
pub trait Seq { type Out; fn end(self) -> u8; }
pub trait Map2 { fn end(self) -> u8; }
pub struct Comp;
impl Seq for Comp { type Out = u8; fn end(self) -> u8 { 1 } }
impl Map2 for Comp {
    fn end(self) -> u8 {
        Seq::end(self)
    }
}
impl crate::base::Parts for Comp {
    fn day(&self) -> u8 { 1 }
    fn go(&self) {}
}
fn both(c: Comp) {
    <Comp as Map2>::end(c);
}
fn dynp(p: &dyn Parts) {
    p.day();
}
