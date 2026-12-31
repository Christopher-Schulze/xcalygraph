use super::*;

pub fn from_parent() -> u32 {
    let value = Counter::new(); //= counter_new
    value.count() //= counter_count
}

pub fn qualified() {
    super::draw(); //= pdraw
    crate::opened::announce(); //= pshout
}

mod other {
    pub struct Counter;
    impl Counter {
        pub fn new() -> Self { Self } //@other_new
        pub fn count(&self) -> u32 { 1 } //@other_count
    }

    pub fn local() -> u32 {
        Counter::new().count() //= other_new other_count
    }

    use super::*;
}

pub fn pid() -> u32 { id() }
pub fn current() -> u32 { read() } //= read_plus read_port
