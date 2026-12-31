use crate::rng::{Distribution, RngExt};
use rand_core::Rng;
pub trait SampleUniform: Sized { type Sampler: UniformSampler<X = Self>; }
pub trait UniformSampler: Sized {
    type X;
    fn new(low: Self::X) -> Result<Self, ()>; //@unew
    fn single<R: Rng>(low: Self::X, rng: &mut R) -> Self::X { loop {} } //@usingle
    fn draw(&self) -> Self::X; //@udraw
}
pub struct Uniform<X: SampleUniform>(X::Sampler);
impl<X: SampleUniform> Uniform<X> {
    pub fn make(low: X) -> Self {
        let made = X::Sampler::new(low).unwrap(); //= unew
        Uniform(made)
    }
    pub fn once<R: Rng + ?Sized>(low: X, rng: &mut R) -> X {
        X::Sampler::single(low, rng) //= usingle
    }
    pub fn go(&self) -> X {
        self.0.draw() //= udraw
    }
}
pub struct Flat;
impl Distribution<u8> for Flat { fn sample<R: Rng + ?Sized>(&self, rng: &mut R) -> u8 { 1 } } //@flat
pub fn a1<R: Rng + ?Sized>(rng: &mut R) -> u8 {
    rng.sample(Flat) //= rsample
}
pub fn a2<R>(rng: &mut R) -> u8 where R: Rng + ?Sized {
    rng.sample_iter(Flat) //= riter
}
pub fn a3() -> u8 {
    let mut rng = crate::rng::rng(3); //= mkrng
    rng.sample(Flat) //= rsample
}
pub fn a4(rng: &mut Other) -> u8 {
    rng.sample(Flat) //= osample
}
pub struct Other;
impl Other { fn sample(&mut self, f: Flat) -> u8 { 2 } } //@osample
