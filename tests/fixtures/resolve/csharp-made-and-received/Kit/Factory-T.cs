namespace Shop;
public class Factory<T> : Factory //@f1
{
    public new T Get(string a) => default; //@f1_get
}
[System.Serializable] //@late
public class LateException : System.Exception
{
    public LateException() { }
    public LateException(string a) : base(a) { }
}
