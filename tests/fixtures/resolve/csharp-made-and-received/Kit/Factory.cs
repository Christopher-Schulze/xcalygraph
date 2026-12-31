using System;
namespace Shop;
public class Factory //@f0
{
    public Row Get(string a) => new Row(); //@f0_get
    public T Get<T>(string a) => default; //@f0_getT
}
public class Row { public void Info() {} } //@frow
