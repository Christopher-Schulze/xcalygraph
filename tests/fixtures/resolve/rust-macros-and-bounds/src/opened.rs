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
