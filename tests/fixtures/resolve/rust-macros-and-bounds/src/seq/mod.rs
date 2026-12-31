mod slice;
mod user;
#[path = "index.rs"]
mod index_;
pub mod index {
    pub use super::index_::*;
    pub fn sample_array() {}
}
mod plain_;
pub mod named { pub use super::plain_::*; }
pub mod single { pub use super::plain_::draw; }
pub mod whole { pub use super::plain_; }
pub(crate) mod prelude {
    pub(crate) use super::plain_::draw as pull;
    pub(crate) use super::plain_::shout;
    pub(crate) fn inner() {} //@pinner
}
