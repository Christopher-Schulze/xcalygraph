namespace Shop.Bounds;

public interface INote { }

public interface ISale : INote { }

public class Plain { public void Good() { } }

public class Bound { public void Good() { } public void Best() { } }

public class Box<T> { public T First; }

public static class Boxes
{
    public static Plain Size(this Box<Bound> box) { return null; }
}

public class Hub
{
    public Plain Push(object note) { return null; }
    public Bound Push<T>(T note)
        where T : INote
    {
        return null;
    }

    void Free<T>(T note) { Push(note).Good(); }

    void Same<T>(T note) where T : INote { Push(note).Best(); }

    void Below<T>(T note)
        where T : ISale
    {
        Push(note).Best();
    }

    void Other<T>(T note) where T : class { Push(note).Good(); }

    void Extends(Box<Bound> box) { box.Size().Good(); }
}
