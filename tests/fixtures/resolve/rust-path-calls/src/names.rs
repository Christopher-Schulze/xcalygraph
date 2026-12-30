use crate::ast;
use crate::ast::Node;
pub fn escape(s: &str) -> u8 { 1 }
pub mod sub { pub fn is_a(s: &str) -> u8 { 1 } }
fn is_a() {
    use crate::names::sub::is_a;
    is_a("ab");
}
mod tests {
    #[test]
    fn escape() {
        use super::escape;
        assert_eq!(1, escape("x"));
    }
}
fn walk(ast: &Node) {
    ast::visit(ast, 1);
}
pub struct Values { inner: u8 }
enum Cursor { Head, Values(usize) }
fn cursor(n: Option<usize>) -> Cursor {
    use self::Cursor::*;
    n.map(|l| Values(l)).unwrap_or(Head)
}
fn call_wrap(t: &str) {
    crate::wrap(t);
}
fn call_wrap2(t: &str) {
    use crate::wrap;
    wrap(t);
}
fn call_wrap3(t: &str) {
    crate::wrap::wrap(t);
}
