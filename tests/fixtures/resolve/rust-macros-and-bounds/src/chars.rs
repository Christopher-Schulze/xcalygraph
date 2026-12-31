pub trait AsChar { fn is_space(self) -> bool; fn len(self) -> usize; }
impl AsChar for u8 {
    fn is_space(self) -> bool { self == b' ' } //@u8space
    fn len(self) -> usize { 1 } //@u8len
}
impl AsChar for &u8 {
    fn is_space(self) -> bool { (*self).is_space() } //= u8space
    fn len(self) -> usize { (*self).len() } //= u8len
}
impl AsChar for char {
    fn is_space(self) -> bool { self == ' ' } //@chspace
    fn len(self) -> usize { self.len_utf8() } //@chlen
}
impl AsChar for &char {
    fn is_space(self) -> bool { (*self).is_space() } //= chspace
    fn len(self) -> usize { (*self).len() } //= chlen
}
pub trait Find<T> { fn find(&self, sub: T) -> usize; }
impl<'s> Find<&'s [u8]> for &[u8] {
    fn find(&self, sub: &'s [u8]) -> usize { sub.len() } //@fbytes
}
impl<'s> Find<&'s str> for &[u8] {
    fn find(&self, sub: &'s str) -> usize { self.find(sub.as_bytes()) } //@fstr
}
impl Find<char> for &[u8] {
    fn find(&self, sub: char) -> usize { sub as usize } //@fchar
}
impl<'s> Find<&'s str> for &str {
    fn find(&self, sub: &'s str) -> usize {
        self.as_bytes().find(sub) //= fstr
    }
}
impl Find<char> for &str {
    fn find(&self, sub: char) -> usize {
        self.as_bytes().find(sub) //= fchar
    }
}
