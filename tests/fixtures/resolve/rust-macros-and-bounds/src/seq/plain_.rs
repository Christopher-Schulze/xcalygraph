pub fn draw() {} //@pdraw
pub fn shout() {} //@pshout
pub struct Counter(u32);
impl Counter {
    pub fn new() -> Self { Self(0) } //@counter_new
    pub fn count(&self) -> u32 { self.0 } //@counter_count
}
