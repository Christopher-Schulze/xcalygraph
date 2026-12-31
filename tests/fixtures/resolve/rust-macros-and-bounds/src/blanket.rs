pub trait Source<T>: Sized {}
pub struct Packet<H>(H);
impl<H> Packet<H> {
    pub fn finish(self) -> H { self.0 } //@finish_packet
}

pub trait SendExt<T>: Source<T> {
    fn pack(self) -> Packet<Self>;
    fn send(self) -> Self;
}

impl<H, T> SendExt<T> for H
where
    H: Source<T>,
{
    fn pack(self) -> Packet<Self> { Packet(self) } //@pack_self

    fn send(self) -> Self {
        self.pack().finish() //= pack_self finish_packet
    }
}

mod other {
    pub struct H(pub usize);
    pub struct Packet(pub usize);
    impl Packet {
        pub fn finish(self) -> usize { self.0 } //@finish_other
    }
    pub trait SendExt {
        fn pack(self) -> Packet;
        fn send(self) -> usize;
    }
    impl SendExt for H {
        fn pack(self) -> Packet { Packet(self.0) } //@pack_other
        fn send(self) -> usize {
            self.pack().finish() //= pack_other finish_other
        }
    }
}
