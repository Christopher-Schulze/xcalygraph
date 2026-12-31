using System;
using System.Collections.Generic;
namespace Shop.Base;
public abstract partial class Token : IJ<Token>, ILine
#if HAVE_ICLONEABLE
    , ICloneable
#endif
{
    public void Select(string a) { } //@t_select
    public override string ToString() { return ToString(1); } //@t_str
    public string ToString(int a) { return ""; } //@t_str1
}
public abstract partial class Holder : Token, IList<Token>
#if HAVE_COMPONENT_MODEL
    , ITypedList
#endif
    , IList
{
    public void Fill() { } //@h_fill
}
public partial class Obj : Holder, IDictionary<string, Token?>
#if HAVE_X
    , IFoo
#endif
{
    public void Own() { } //@o_own
}
