mod coalesce;
pub fn wrap(t: &str) {}
pub use self::coalesce::*;
pub fn uses(t: &str) {
    coalesce(t);
}
