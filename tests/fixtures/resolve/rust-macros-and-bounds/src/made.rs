macro_rules! handler {
    ( $name:ident, GET ) => {
        handler!(
            /// Doc
            $name,
            GET
        );
    };
    ( $name:ident, $method:ident ) => {
        handler!(
            #[doc = "x"]
            ///
            $name,
            $method
        );
    };
    ( $(#[$m:meta])+ $name:ident, $method:ident ) => {
        $(#[$m])+
        pub fn $name<H>(handler: H) -> Router { on(Filter::$method, handler) }
    };
}
pub struct Router;
impl Router { pub fn merge(self) -> Self { self } } //@merge
pub fn on<H>(f: u8, h: H) -> Router { Router } //@mon
handler!(get, GET); //@get
handler!(post, POST); //@post
pub fn routes() {
    get(1).merge(); //= get merge
}
pub fn more() {
    post(1); //= post
}
cfg_if::cfg_if! {
    if #[cfg(unix)] {
        pub fn plat() {} //@plat1
    } else {
        pub fn plat() {} //@plat2
    }
}
pub fn on_plat() {
    plat(); //= plat1 plat2
}
// Each rule hands on to thirty others: the reader stops after a bounded number of them.
macro_rules! fan {
    ($name:ident) => {
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
        fan!($name);
    };
}
fan!(never);
