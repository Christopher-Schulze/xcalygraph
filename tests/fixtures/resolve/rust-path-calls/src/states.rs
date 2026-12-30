use std::marker::PhantomData;
use crate::calls::{Seq, Comp};
pub struct Head;
pub struct Body;
pub struct Call<S> { n: u8, s: PhantomData<S> }
impl<S> Call<S> {
    fn state<T>(self) -> Call<T> { loop {} }
    pub fn shared(&self) {}
}
impl Call<Head> {
    pub fn new() -> Self { loop {} }
    pub fn write(&mut self, n: u8) {
        self.is_done();
        self.shared();
    }
    pub fn is_done(&self) -> bool { true }
    pub fn proceed(self) -> Call<Body> { self.state() }
}
impl Call<Body> {
    pub fn write(&mut self, n: u8) {
        self.is_done();
    }
    pub fn is_done(&self) -> bool { true }
    pub fn proceed(self) -> Call<Head> { loop {} }
}
fn run(mut call: Call<Head>) {
    call.write(1);
    let mut next = call.proceed();
    next.is_done();
}
fn run2() {
    let mut c = Call::<Head>::new();
    c.write(2);
}
fn run3(call: Call<Body>) {
    let h = call.proceed();
    h.is_done();
}
struct Counter;
fn dropping() {
    struct Local;
    impl Drop for Local { fn drop(&mut self) {} }
    drop(Local);
}
pub struct Data;
impl Data { fn load(&self) {} }
pub struct Ping;
impl Ping { fn load(&self) {} }
pub struct Extra(pub u8);
pub enum Frame { Data(Data), Ping(Ping), Extra(u8) }
use self::Frame::*;
fn frames(f: &Frame) {
    match *f {
        Data(ref frame) => frame.load(),
        _ => {}
    }
}
pub trait Sub { fn level(&self) -> u8; }
impl<S: Sub + ?Sized> Sub for Box<S> {
    fn level(&self) -> u8 {
        self.as_ref().level()
    }
}
mod sock {
    use std::net;
    pub struct UdpSocket;
    impl UdpSocket { pub fn bind(n: u8) {} }
    fn out(n: u8) {
        net::UdpSocket::bind(n);
    }
}
