pub struct Two<'a> { path: Option<&'a str> }
impl<'a> Two<'a> {
  fn one(p: &str) -> Two<'_> { Two { path: None } } //@qone
  fn b1(&self) { let q = self.path.map(Two::one); }
  fn b2(&self) { let f = Two::one; }
  fn b3(&self) { go(Two::one); }
}
pub struct Three { path: Option<u8> }
impl Three {
  fn uno(p: u8) -> Three { Three { path: None } } //@quno
  fn c1(&self) { let q = self.path.map(Three::uno); }
  fn c2(&self) { let f = Three::uno; }
}
fn go<F>(f: F) {} //@qgo
