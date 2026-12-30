use std::fmt;
pub struct Date { d: u8 }
impl Date {
    pub fn day(&self) -> u8 { self.d }
    pub fn fmt(&mut self) {}
    pub fn index(&self, n: usize) -> usize { n }
}
pub trait Parts { fn day(&self) -> u8; fn go(&self); }
impl Parts for Date {
    fn day(&self) -> u8 {
        Self::day(self)
    }
    fn go(&self) {
        self.day();
    }
}
pub trait Like { fn fmt(&mut self); fn other(&mut self); }
impl Like for Date {
    fn fmt(&mut self) {
        self.fmt();
    }
    fn other(&mut self) {}
}
impl std::ops::Index<std::ops::Range<usize>> for Date {
    type Output = u8;
    fn index(&self, r: std::ops::Range<usize>) -> &u8 {
        self.index(r.start);
        &self.d
    }
}
pub struct Both { date: Date }
impl Both {
    pub fn date(&self) -> &Date { &self.date }
    pub fn day(&self) -> u8 {
        self.date().day()
    }
}
impl fmt::Display for Date {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str("") }
}
impl fmt::Debug for Date {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
pub struct Outer { inner: Date, list: Vec<Date> }
impl fmt::Display for Outer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.inner, f)?;
        fmt::Debug::fmt(&self.list, f)?;
        Ok(())
    }
}
