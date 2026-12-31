use crate::proto;
use std::pin::Pin;
type Dispatcher<T, B> =
    proto::dispatch::Dispatcher<proto::dispatch::Client<B>, T>;
pub struct Connection<T, B> { inner: Dispatcher<T, B>, own: proto::dispatch::Dispatcher<T, B> }
impl<T, B> Connection<T, B> {
    pub fn a(self) -> T {
        self.inner.into_inner() //= dinner
    }
    pub fn b(&mut self) {
        self.inner.again(); //= dagain
    }
    pub fn c(&mut self) {
        self.own.again(); //= dagain
    }
    pub fn d(&mut self, cx: &mut Context<'_>) {
        Pin::new(&mut self.inner).poll(cx); //= dpoll
    }
    pub fn e() {
        let c = proto::Conn::new(); //= cnew
    }
}
type Renamed<T, B> = proto::dispatch::Dispatcher<proto::dispatch::Client<B>, T>;
type Direct<T> = crate::proto::h1::dispatch::Dispatcher<T, T>;
type Plain<T> = proto::Conn;
pub struct Second<T, B> { one: Renamed<T, B>, two: Direct<T>, three: Plain<T> }
impl<T, B> Second<T, B> {
    pub fn a(&mut self) {
        self.one.again(); //= dagain
    }
    pub fn b(&mut self) {
        self.two.again(); //= dagain
    }
}
pub trait Read { fn poll_read(self: Pin<&mut Self>, cx: u8) -> u8; } //@tread
pub trait Write { fn poll_write(self: Pin<&mut Self>, cx: u8) -> u8; } //@twrite
impl<P> Read for Pin<P> where P: DerefMut, P::Target: Read {
    fn poll_read(self: Pin<&mut Self>, cx: u8) -> u8 { 1 } //@pread
}
pub struct Buffered<T, B> { io: T, b: B }
impl<T, B> Buffered<T, B> where T: Read + Write + Unpin, B: Clone {
    fn a(&mut self) {
        Pin::new(&mut self.io).poll_read(1); //= tread pread
    }
    fn b(&mut self) {
        ready!(Pin::new(&mut self.io).poll_write(1)); //= twrite
    }
}
pub struct Rewind<T> { inner: T }
impl<T> Rewind<T> { fn poll_read(self: Pin<&mut Self>, cx: u8) -> u8 { 2 } } //@rread
pub struct Up { io: Rewind<u8> }
impl Up {
    pub fn c(&mut self) { //@upc
        Pin::new(&mut self.io).poll_read(1); //= rread
    }
}
mod own {
    use crate::made;
    fn a() {
        made::on(1, 2); //= mon
    }
    struct Http(super::Up);
    enum Tx { One(super::Up), Two(super::Rewind<u8>) }
    fn b(t: &mut Tx) {
        match t {
            Tx::One(up) => up.c(), //= upc
            Tx::Two(it) => { it.poll_read(1); } //= rread
        }
    }
}
