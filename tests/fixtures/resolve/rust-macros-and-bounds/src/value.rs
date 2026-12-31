pub enum Value { Null, F(f64) }
impl From<f32> for Value { fn from(f: f32) -> Self { Value::Null } } //@vf32
impl From<f64> for Value { fn from(f: f64) -> Self { Value::Null } } //@vf64
impl From<bool> for Value { fn from(f: bool) -> Self { Value::Null } } //@vbool
impl<T: Into<Value>> From<Vec<T>> for Value { fn from(f: Vec<T>) -> Self { Value::Null } } //@vvec
impl From<()> for Value { fn from(f: ()) -> Self { Value::Null } } //@vunit
pub struct Ser;
impl Ser {
    fn f1(self, float: f32) -> Result<Value, ()> {
        Ok(Value::from(float)) //= vf32
    }
    fn f2(self, float: f64) -> Result<Value, ()> {
        Ok(Value::from(float)) //= vf64
    }
    fn f3(self, on: bool) -> Value {
        Value::from(on) //= vbool
    }
}
