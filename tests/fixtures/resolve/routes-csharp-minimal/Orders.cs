namespace Shop;

public static class Orders
{
    public static RouteGroupBuilder MapOrders(this IEndpointRouteBuilder routes)
    {
        var group = routes.MapGroup("orders");
        group.MapDelete("/{id}", Remove).AddEndpointFilter<Audit>();
        group.MapPost("/", (Store store) => store.Create());
        return group;
    }

    public static void MapGhosts(this IEndpointRouteBuilder routes) => routes.MapGet("/ghost", Ghost);

    static void Remove(int id) { }
    static void Ghost() { }
}

public class Store { public int Create() => 1; }
public class Audit { }
public class Tenant { }
