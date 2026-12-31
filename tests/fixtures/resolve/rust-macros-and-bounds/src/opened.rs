use crate::seq::*;
use named::draw;
use crate::prim::char;
fn f1() {
    draw(); //= pdraw
}
fn f2() {
    char('+'); //= pchar
}
fn f3(a: u8) -> char { a as char }
use named::Counter;
pub use named::shout as announce;
mod child;

use crate::port;
fn emit<W: port::Write>(sink: &mut W, bytes: &[u8]) {
    let _ = sink.write_all(bytes);
}

trait Measure {
    type Counter;
}
impl Measure for u8 {
    type Counter = u16;
}
macro_rules! accept {
    ($name:ident) => {
        fn $name(value: Counter) -> u32 { value.count() }
    };
}
accept!(read_count);

use std::process::id;
mod hidden {
    use crate::prim::*;
}
#[cfg(unix)]
use crate::plus::*;
#[cfg(not(unix))]
use crate::port::*;
use detail::read;
