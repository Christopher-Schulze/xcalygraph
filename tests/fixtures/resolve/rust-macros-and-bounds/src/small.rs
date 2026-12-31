#[cfg(target_pointer_width = "32")]
type Inner = super::plus::Plus128;
#[cfg(target_pointer_width = "64")]
type Inner = super::plus::Plus256;
pub struct Small(Inner);
impl Small {
    pub fn go(&self) {
        self.0.step(); //= p128 p256
    }
    pub fn make() -> Small {
        let made = Inner::seed(); //= p128 p256
        Small(made)
    }
}
#[cfg(feature = "simd")]
fn scan(b: u8) -> u8 { 1 } //@scan1
#[cfg(not(feature = "simd"))]
fn scan(b: u8) -> u8 { 2 } //@scan2
pub fn use_scan() {
    scan(1); //= scan1 scan2
}
