pub struct Plus128;
impl Plus128 { pub fn step(&self) {} pub fn seed() -> Self { Plus128 } } //@p128
pub struct Plus256;
impl Plus256 { pub fn step(&self) {} pub fn seed() -> Self { Plus256 } } //@p256

pub mod detail {
    pub fn read() -> u32 { 1 } //@read_plus
}
