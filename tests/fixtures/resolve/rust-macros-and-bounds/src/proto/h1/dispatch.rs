use super::Conn;
pub(crate) struct Dispatcher<D, T> { conn: Conn, d: D, t: T }
pub(crate) struct Client<B>(B);
impl<D, T> Dispatcher<D, T> {
    pub(crate) fn into_inner(self) -> T { self.t } //@dinner
    pub(crate) fn again(&mut self) {} //@dagain
}
impl<D, T> std::future::Future for Dispatcher<D, T> {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> { loop {} } //@dpoll
}
