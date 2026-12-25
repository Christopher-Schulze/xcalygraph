namespace Shop;

public static class Routes
{
    public const string Base = "/api/v1";
}

public class Program
{
    public static void Main(string[] args)
    {
        var app = WebApplication.CreateBuilder(args).Build();
        var items = app.MapGroup(Routes.Base).RequireAuthorization();
        items.MapGet("/items", List);
        items.MapGet("/health", Health).AllowAnonymous();
        app.MapMethods("/both", new[] { "GET", "HEAD" }, List);
        app.UseEndpoints(endpoints => { endpoints.MapGet("/old", List); });
    }

    static void List() { }
    static void Health() { }
}
