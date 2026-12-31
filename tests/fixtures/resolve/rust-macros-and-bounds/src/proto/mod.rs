cfg_feature! {
    #![feature = "http1"]
    pub(crate) mod h1;
    pub(crate) use self::h1::Conn;
    #[cfg(feature = "client")]
    pub(crate) use self::h1::dispatch;
}
