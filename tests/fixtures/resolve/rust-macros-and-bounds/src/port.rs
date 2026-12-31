pub use self::backend::Write;

#[cfg(not(feature = "std"))]
#[path = "local_io.rs"]
mod backend;

#[cfg(feature = "std")]
use std::io as backend;

pub mod detail {
    pub fn read() -> u32 { 2 } //@read_port
}
