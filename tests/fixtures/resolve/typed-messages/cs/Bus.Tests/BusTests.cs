using Xunit;

namespace Bus.Tests;

class FakeBus : IBus
{
    public void Post(object message) { }
}

public class BusTests
{
    private readonly IBus _bus = Make();

    [Fact]
    public void Posts()
    {
        _bus.Post(1);
    }
}
