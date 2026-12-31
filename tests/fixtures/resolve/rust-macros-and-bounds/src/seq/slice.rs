use super::index;
pub trait IndexedRandom {
    fn sample(&self, n: usize) {
        let x = Held { indices: index::sample(3) }; //= isample
    }
    fn other(&self) {
        index::sample(3).into_it() //= isample iinto
    }
}
pub struct Held { indices: super::index_::IndexVec }
use super::{named, single};
fn f1() {
    named::draw(); //= pdraw
}
fn f2() {
    single::draw(); //= pdraw
}
fn f3() {
    super::index_::sample(3); //= isample
}

struct Local;
impl Local {
    fn sample(&self, n: usize) -> usize { n } //@local_sample
}
fn local(index: Local) -> usize {
    index.sample(3) //= local_sample
}
