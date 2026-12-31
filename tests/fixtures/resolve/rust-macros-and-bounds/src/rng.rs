use rand_core::Rng;
pub trait Distribution<T> { fn sample<R: Rng + ?Sized>(&self, rng: &mut R) -> T; } //@dsample
pub trait RngExt: Rng {
    fn sample<T, D: Distribution<T>>(&mut self, distr: D) -> T { //@rsample
        distr.sample(self) //= dsample flat
    }
    fn sample_iter<T, D: Distribution<T>>(self, distr: D) -> T where Self: Sized { loop {} } //@riter
}
impl<R: Rng + ?Sized> RngExt for R {}
pub fn rng(seed: u64) -> impl Rng { rand_core::make(seed) } //@mkrng
