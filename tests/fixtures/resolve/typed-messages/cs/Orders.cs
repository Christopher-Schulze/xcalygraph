using MediatR;

namespace Shop;

public record GetOrders(string User) : IRequest<int>;

public class GetOrdersHandler : IRequestHandler<GetOrders, int>
{
    public Task<int> Handle(GetOrders request, CancellationToken token) => Task.FromResult(1);
}

public record Order(int Id);

public record GetOrder(int Id) : IRequest<Order>;

public class GetOrderHandler : IRequestHandler<GetOrder, Order>
{
    public Task<Order> Handle(GetOrder request, CancellationToken token) => Task.FromResult(new Order(1));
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

    public Task<Order> One() => _mediator.Send(new GetOrder(1));

    public void Untyped(object request) => _mediator.Send(request);
}
