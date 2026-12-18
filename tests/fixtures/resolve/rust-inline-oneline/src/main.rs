//! One-line inline modules resolve like multi-line ones, through every path shape.

pub mod one { pub fn alpha() -> u32 { 1 } pub fn beta() -> u32 { 2 } pub fn gamma() -> u32 { 3 } pub fn delta() -> u32 { 4 } }

pub mod two {
    pub fn alpha2() -> u32 {
        1
    }
    pub fn beta2() -> u32 {
        2
    }
    pub fn gamma2() -> u32 {
        3
    }
    pub fn delta2() -> u32 {
        4
    }
}

mod nested { pub mod deep { pub fn worker() -> u32 { 5 } } }

use crate::one::beta as beta_import;
use crate::two::beta2 as beta2_import;

fn main() {
    one::alpha();
    two::alpha2();
    beta_import();
    beta2_import();
    nested::deep::worker();
}

mod other {
    pub fn use_it() {
        crate::one::gamma();
        super::one::delta();
        crate::two::gamma2();
        super::two::delta2();
    }
}
