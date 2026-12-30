use std::path::Path;
#[cfg(unix)]
fn device_num<P: AsRef<Path>>(path: P) -> std::io::Result<u64> {
    Ok(1)
}
#[cfg(windows)]
fn device_num<P: AsRef<Path>>(path: P) -> std::io::Result<u64> {
    Ok(1)
}
#[cfg(not(any(unix, windows)))]
fn device_num<P: AsRef<Path>>(_: P) -> std::io::Result<u64> {
    Ok(1)
}
pub struct Text;
impl std::ops::Index<usize> for Text { type Output = u8; fn index(&self, n: usize) -> &u8 { &1 } }
impl std::ops::Index<Text> for str { type Output = str; fn index(&self, n: Text) -> &str { self } }
pub struct Error;
impl From<Error> for std::io::Error { fn from(e: Error) -> Self { panic!() } }
fn list(args: Vec<String>, names: &[&str]) {
    let a = args[0].len();
    names[1].len();
}
fn conv(err: Error) -> std::io::Error {
    std::io::Error::from(err)
}
fn conv2(err: std::num::ParseIntError) -> std::io::Error {
    std::io::Error::from(err)
}
fn conv3() {
    let x = unknown();
    std::io::Error::from(x)
}
#[cfg(test)]
mod tests {
    use super::{device_num, Text};
    #[test]
    fn same() {
        if device_num("a").unwrap() == device_num("/sys").unwrap() {
            return;
        }
    }
}
