use std::collections::{BTreeMap, HashMap};
use std::io;
use std::ops::{AddAssign, Add, Deref, Neg, Index};
pub mod walk;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind { A, B }
impl Kind { pub fn label(&self) -> &'static str { "" } //@klabel
  pub fn text(&self) -> &'static str { "" } //@ktext
}
pub struct Other;
impl Other { pub fn label(&self) -> &'static str { "" } //@olabel
  pub fn text(&self) {} //@otext
}
pub trait Flag { fn kind(&self) -> Kind; } //@tkind
pub static FLAGS: &[&dyn Flag] = &[&Debug, &Clone];
#[derive(Clone)]
pub struct Debug; //@debug
pub struct Clone; //@clonef
impl Flag for Debug { fn kind(&self) -> Kind { Kind::A } }
impl Flag for Clone { fn kind(&self) -> Kind { Kind::A } }
pub fn r1() {
  let mut cats = BTreeMap::new();
  for flag in FLAGS.iter().copied() { let mut cat = cats.entry(flag.kind()).or_insert(String::new()); cat.push('a'); }
  for (cat, value) in cats.iter() {
    let v = format!("{name}", name = cat.label()); //= klabel
  }
}
pub fn r2() { let mut m = HashMap::new(); m.insert(Kind::A, Other); for (k, v) in &m { k.text(); v.text(); } } //= ktext otext
#[derive(Clone, Default)]
pub struct Stats { pub n: u64 } //@stats
impl Add for Stats { type Output = Stats; fn add(self, rhs: Stats) -> Stats { rhs } } //@sadd
impl<'a> Add<&'a Stats> for Stats { type Output = Stats;
  fn add(self, rhs: &'a Stats) -> Stats { self } //@saddr
}
impl AddAssign for Stats { fn add_assign(&mut self, rhs: Stats) { *self += &rhs; } } //@sassign
impl<'a> AddAssign<&'a Stats> for Stats {
  fn add_assign(&mut self, rhs: &'a Stats) { self.n += rhs.n; } //@sassignr
}
impl Neg for Stats { type Output = Stats; fn neg(self) -> Stats { self } } //@sneg
pub struct Held { stats: Option<Stats>, tokens: Tokens }
impl Held {
  pub fn stats(&self) -> Option<&Stats> { self.stats.as_ref() } //@hstats
  pub fn r3(&self, mut to: Option<Stats>) { if let Some(ref mut stats) = to { *stats += self.stats().unwrap(); } }
  pub fn r4(&self, a: Stats, b: Stats) -> Stats { a + b }
  pub fn r5(&self, a: Stats, b: &Stats) -> Stats { a + b }
  pub fn r6(&self, a: Stats) -> Stats { -a } //= sneg
  pub fn r7(&self) { for t in &*self.tokens { t.go(); } } //= tderef tgo
}
pub struct Token;
impl Token { pub fn go(&self) {} } //@tgo
pub struct Tokens(Vec<Token>);
impl Deref for Tokens { type Target = Vec<Token>;
  fn deref(&self) -> &Vec<Token> { &self.0 } //@tderef
}
impl Index<usize> for Tokens { type Output = Token; fn index(&self, i: usize) -> &Token { &self.0[i] } } //@tindex
pub fn r8(t: &Tokens) { t[0].go(); } //= tindex tgo
pub trait SinkError: Sized {
  fn message<T: std::fmt::Display>(m: T) -> Self; //@smsg
  fn config(e: String) -> Self { Self::message(e) } //@scfg
}
impl SinkError for io::Error {
  fn message<T: std::fmt::Display>(m: T) -> io::Error { io::Error::new(io::ErrorKind::Other, m.to_string()) } //@iomsg
}
pub trait Sink { type Error: SinkError; fn go(&self) -> Result<(), Self::Error>; }
pub fn r9(r: Result<(), String>) -> io::Result<()> { r.map_err(io::Error::message)?; Ok(()) }
pub fn s1<S: Sink>(r: Result<(), String>, s: S) -> Result<(), S::Error> { r.map_err(S::Error::config)?; Ok(()) }
pub trait Captures { fn get(&self, i: usize) -> Option<usize>; } //@cget
pub trait Matcher { type Captures: Captures;
  fn each<F>(&self, caps: &mut Self::Captures, matched: F) where F: FnMut(&Self::Captures) -> bool { } //@meach
}
impl<'a, M: Matcher> Matcher for &'a M { type Captures = M::Captures;
  fn each<F>(&self, caps: &mut Self::Captures, matched: F) where F: FnMut(&Self::Captures) -> bool { (*self).each(caps, matched) } //@meachr
}
pub trait Matcher2 {
    /// caps
    type Captures: Captures;
    type Error: std::fmt::Display;
    fn iter_at<F>(
        &self,
        haystack: &[u8],
        at: usize,
        caps: &mut Self::Captures,
        mut matched: F,
    ) -> Result<(), Self::Error>
    where
        F: FnMut(&Self::Captures) -> bool,
    { todo!() }
}
impl<'a, M: Matcher2> Matcher2 for &'a M {
    type Captures = M::Captures;
    type Error = M::Error;
    fn iter_at<F>(
        &self,
        haystack: &[u8],
        at: usize,
        caps: &mut Self::Captures,
        matched: F,
    ) -> Result<(), Self::Error>
    where
        F: FnMut(&Self::Captures) -> bool,
    { (*self).iter_at(haystack, at, caps, matched) }
}
pub fn z1<M, F>(matcher: M, bytes: &[u8], range: std::ops::Range<usize>, caps: &mut M::Captures) -> Result<(), M::Error> where M: Matcher2 {
    matcher.iter_at(bytes, range.start, caps, |caps| {
        let m = caps.get(0).unwrap(); //= cget
        true
    })
}
pub fn z2<M>(matcher: M, bytes: &[u8], caps: &mut M::Captures) where M: Matcher2 {
    matcher.iter_at(bytes, 1, caps, |c| { c.get(0); true });
}
pub struct Wrong; impl Wrong { pub fn get(&self, i: usize) -> usize { i } } //@wget
pub fn s2<M: Matcher>(m: M, caps: &mut M::Captures) { m.each(caps, |caps| { caps.get(0).unwrap(); true }); }
pub enum Data<'a> { Text { t: &'a str } }
impl<'a> Data<'a> {
  #[cfg(unix)]
  fn from_path(p: &str) -> Data<'_> { Data::Text { t: p } } //@dpathu
  #[cfg(not(unix))]
  fn from_path(p: &str) -> Data<'_> { Data::Text { t: p } } //@dpathn
}
pub struct Begin<'a> { path: Option<&'a str> }
impl<'a> Begin<'a> { fn s3(&self) -> Option<Data<'a>> { self.path.map(Data::from_path) } }
pub mod y;
pub mod y2;
pub mod y3;
pub mod y4;
