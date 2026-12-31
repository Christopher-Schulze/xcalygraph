pub enum WalkState { Continue, Quit } //@wstate
pub struct Glob { g: String }
impl Glob { pub fn regex(&self) -> &str { &self.g } } //@gregex
pub struct Regex2; impl Regex2 { pub fn regex(&self) -> &str { "" } } //@rregex
pub enum Strat { Lit(String), Re }
impl Strat { pub fn new(g: &Glob) -> Strat { Strat::Re } } //@snew
pub fn t1<I, G>(globs: I) where I: IntoIterator<Item = G>, G: AsRef<Glob> {
  for (i, p) in globs.into_iter().enumerate() {
    let p = p.as_ref();
    match Strat::new(p) { //= snew
      Strat::Lit(l) => { let x = p.regex(); } //= gregex
      Strat::Re => {}
    }
  }
}
