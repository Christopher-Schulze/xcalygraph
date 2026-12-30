namespace Shop.Tests;

public class Sink { }

public class Row
{
    public void Good() { }
}

public class Page
{
    public void Bad() { }
    public void Good() { }
}

public class Map
{
    public Row Over(string source, Level level) { return null; }
    public Page Over(string source, Sink sink) { return null; }
}

public interface ILog
{
    ILog With(string name, object value);
}

public class Log : ILog
{
    public ILog With(string name, object value) { return this; }
    public ILog Near(string name, int size, int more) { return this; }
}

public static class More
{
    public static Row With<T>(this ILog log, Level level, string name, T value) { return null; }
    public static Row Near(this ILog log, Level level, int size, int more) { return null; }
    public static void Say(this Sink sink, Level level) { }
}

public static class Some
{
    public static Page Row(string text, params object[] values) { return null; }
    public static Row Row(DateTime? at = null, int size = 1) { return null; }
}

public class Uses
{
    static Page Read(string text, string more = null) { return null; }
    static Row Read(string text, out Row row) { row = null; return null; }
    static Page Fill(Row row, int size) { return null; }
    static Row Fill(ref Row row, int size) { return null; }

    void HandsOut(string text) { Read(text, out var row).Good(); }

    void HandsIn(string text, string more) { Read(text, more).Bad(); }

    void HandsRef(Row row) { Fill(ref row, 1).Good(); }

    void HandsPlain(Row row) { Fill(row, 1).Bad(); }

    void Shifted(Map map, int more)
    {
        var level = Info;
        var other = level + more;
        map.Over("a", other).Good();
    }

    void ExtendsByCount(Log log, Level level) { log.With(level, "a", 1).Good(); }

    void ExtendsByType(Log log, Level level) { log.Near(level, 1, 1).Good(); }

    void SaysNothing(dynamic log) { log.Say("a"); }

    void NamedLikeItsResult() { Some.Row().Good(); }
}
