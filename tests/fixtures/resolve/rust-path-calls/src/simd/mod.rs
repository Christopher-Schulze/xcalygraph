#[cfg(target_arch = "aarch64")]
mod neon;
#[cfg(target_arch = "aarch64")]
pub use self::neon::*;
#[cfg(not(target_arch = "aarch64"))]
mod swar;
#[cfg(not(target_arch = "aarch64"))]
pub use self::swar::*;
fn run() {
    crate::simd::vectored(1);
}
