using Scen = Shop.More.Holder.Inner;
using Shop.More;
namespace Shop.Al;
public class A1 { void H() { Scen s = new Scen { A = 1 }; } } //= inner
public class A2 { void H() { var s = new Scen(); s.Go(); } } //= inner inner_go
