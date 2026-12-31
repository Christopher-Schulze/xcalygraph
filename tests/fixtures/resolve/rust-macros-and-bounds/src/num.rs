pub trait Float: Sized {
    const MASK: Self::Unsigned;
    type Unsigned: Integer;
    fn exponent_limit() -> (i32, i32); //@tlimit
    fn pow10(self, n: i32) -> Self; //@tpow
    fn as_cast(n: u64) -> Self; //@tcast
}
pub trait Integer { fn as_u64(self) -> u64; } //@tu64
impl Float for f32 {
    fn exponent_limit() -> (i32, i32) { (1, 2) } //@f32limit
    fn pow10(self, n: i32) -> f32 { //@f32pow
        let (min, max) = Self::exponent_limit(); //= f32limit
        debug_assert!({
            let (min, max) = Self::exponent_limit(); //= f32limit
            n >= min
        });
        self
    }
}
impl Float for f64 {
    fn exponent_limit() -> (i32, i32) { (1, 3) } //@f64limit
    fn pow10(self, n: i32) -> f64 { //@f64pow
        debug_assert!({
            let (min, max) = Self::exponent_limit(); //= f64limit
            n >= min
        });
        self
    }
}
pub fn exact<F: Float>(m: u64, e: i32) -> Option<F> {
    if e == 0 {
        let float = F::as_cast(m); //= tcast
        Some(float)
    } else {
        let float = F::as_cast(m); //= tcast
        Some(float.pow10(e)) //= tpow f32pow f64pow
    }
}
pub fn masked<F: Float>() -> u64 {
    F::MASK.as_u64() //= tu64
}
