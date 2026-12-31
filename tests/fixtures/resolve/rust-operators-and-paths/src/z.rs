pub struct Debug;
pub struct Plain;
pub trait T {}
pub static K: &[&dyn T] = &[&Debug, &Plain];
pub fn h() -> bool { let d = &Debug; let p = &Plain; true }
pub static M: &[&dyn T] = &[
  &Debug,
  &Plain,
];
