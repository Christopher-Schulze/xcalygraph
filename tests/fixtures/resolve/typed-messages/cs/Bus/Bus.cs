namespace Bus;

public interface ISender
{
    void Post(object message);
}

public interface IBus : ISender { }

public class RealBus : IBus
{
    public void Post(object message) { }
}
