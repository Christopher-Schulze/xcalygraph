using Shop.Base;
namespace Shop.Use;
public class U1 { void T(Obj o) { o.Select("a"); } } //= t_select
public class U2 { void T(Obj o) { o.ToString(); } } //= t_str
public class U3 { void T(Obj o) { o.ToString(1); } } //= t_str1
public class U4 { void T(Obj o) { o.Fill(); } } //= h_fill
public class U5 { void T(Obj o) { o.SelectAsync(); } } //= t_async
public class U6 { void T(Obj o) { o.FillAsync(); } } //= h_async
public class U7 { void T(Obj o) { o.Own(); } } //= o_own
public class U8 { void T(Holder o) { o.Select("a"); } } //= t_select
