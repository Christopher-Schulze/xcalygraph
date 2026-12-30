use crate::base::Date;
pub struct Port(u16);
pub struct Uri;
pub struct Opt;
impl From<Port> for u16 { fn from(p: Port) -> u16 { p.0 } }
impl From<Uri> for u16 { fn from(p: Uri) -> u16 { 1 } }
impl From<usize> for Opt { fn from(n: usize) -> Opt { Opt } }
impl<'a> From<&'a str> for Opt { fn from(n: &'a str) -> Opt { Opt } }
impl From<Port> for Opt { fn from(n: Port) -> Opt { Opt } }
impl From<Vec<u8>> for Opt { fn from(n: Vec<u8>) -> Opt { Opt } }
impl TryFrom<&str> for Uri { type Error = (); fn try_from(s: &str) -> Result<Self, ()> { Err(()) } }
impl TryFrom<Port> for Uri { type Error = (); fn try_from(s: Port) -> Result<Self, ()> { Err(()) } }
fn a(p: Port) { u16::from(p); }
fn b(p: Uri) { u16::from(p); }
fn c() { Opt::from(42_usize); }
fn d() { Opt::from("a"); }
fn e(p: Port) { Opt::from(p); }
fn f(s: &str) { Opt::from(s.to_owned().into_bytes().to_vec()); }
fn g(s: &str) { Uri::try_from(s); }
fn h(p: Port) { Uri::try_from(p); }
fn i(p: Port) { TryFrom::try_from(p) }
fn j() -> Opt { Opt::from(vec![1]) }
impl Default for Opt { fn default() -> Opt { Opt } }
impl Default for Uri { fn default() -> Uri { Uri } }
pub struct Whole { opt: Opt, uri: Uri }
fn k() { let o: Opt = Default::default(); }
fn l() -> Whole {
    Whole {
        opt: Default::default(),
        uri: Uri,
    }
}
fn m() -> Uri {
    Default::default()
}
