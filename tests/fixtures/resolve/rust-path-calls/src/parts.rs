use crate::states::Extra;
pub enum Part { Extra(u8), None }
impl Part {
    fn same(self) -> Part {
        use self::Part::*;
        match self {
            Extra(v) => Extra(v),
            None => None,
        }
    }
}
fn other(n: u8) {
    Extra(n);
}
