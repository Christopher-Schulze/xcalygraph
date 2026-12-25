using MediatR;

namespace Shop;

public record GetOrders(string User) : IRequest<int>;

public class GetOrdersHandler : IRequestHandler<GetOrders, int>
{
    public Task<int> Handle(GetOrders request, CancellationToken token) => Task.FromResult(1);
}

public class NoHandler
{
    public int Handle(GetOrders request) => 1;
}

public class OrderController
{
    private readonly IMediator _mediator;

    public Task<int> Mine() => _mediator.Send(new GetOrders("a"));

    public Task<int> Given(GetOrders query) => _mediator.Send(query);

    public void Untyped(object request) => _mediator.Send(request);
}
