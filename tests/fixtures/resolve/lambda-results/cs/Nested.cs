namespace Shop.Nested;

public static class Texts
{
    public static void Show(this string text) { }
}

public class Line
{
    public void Show() { }
    public void Run() { }
    public static void Share() { }

    public class Inner : Library.Base
    {
        void Calls() { Run(); }
        void Shares() { Share(); }
    }
}

public class Reads
{
    const string template = "{0}";
    void Known() { template.Show(); }
    void Unknown() { Library.Load().Show(); }
}
