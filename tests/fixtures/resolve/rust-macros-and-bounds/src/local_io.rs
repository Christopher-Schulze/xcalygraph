pub trait Write {
    fn write_all(&mut self, bytes: &[u8]) -> usize; //@local_write
}

pub fn send<W: Write>(sink: &mut W, bytes: &[u8]) -> usize {
    sink.write_all(bytes) //= local_write
}
