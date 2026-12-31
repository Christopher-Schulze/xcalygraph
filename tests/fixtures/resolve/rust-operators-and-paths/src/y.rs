use std::io;
use crate::{Matcher, Sink, SinkError, Data};
pub struct Conf;
impl Conf {
  fn check<M: Matcher>(&self, m: M) -> Result<(), String> { Ok(()) } //@ycheck
  pub fn a1<M: Matcher, S: Sink>(&self, m: M, s: S) -> Result<(), S::Error> { self.check(&m).map_err(S::Error::config)?; Ok(()) }
  pub fn a2<S>(&self, r: Result<(), String>, s: S) -> Result<(), S::Error> where S: Sink { r.map_err(S::Error::config)?; Ok(()) }
  pub fn a3<S: Sink>(&self, s: S) -> S::Error { S::Error::config(String::new()) } //= scfg
  pub fn a4(&self, r: Result<(), String>) -> io::Result<()> { r.map_err(io::Error::message) }
  pub fn a5<M>(m: M, caps: &mut M::Captures, mut f: impl FnMut(&M::Captures) -> bool) where M: Matcher { m.each(caps, |caps| { let x = caps.get(0).unwrap(); f(caps) }); }
  pub fn a6<M, F>(m: M, caps: &mut M::Captures, mut append: F) -> Result<(), M::Captures> where M: Matcher, F: FnMut(&M::Captures, &mut Vec<u8>) -> bool {
    m.each(caps, |caps| {
      let x = caps.get(0).unwrap(); //= cget
      if x >= 3 { return false; }
      append(caps, &mut vec![])
    }); //= meach
    todo!()
  }
}
pub struct Two<'a> { path: Option<&'a str> }
impl<'a> Two<'a> {
  #[cfg(unix)] fn make(p: &str) -> Two<'_> { Two { path: None } } //@ymake
  fn one(p: &str) -> Two<'_> { Two { path: None } } //@yone
  fn b1(&self) { self.path.map(Two::one); }
  fn b2(&self) { self.path.map(Two::make); }
  fn b3(&self) { Two::make("a"); } //= ymake
}
