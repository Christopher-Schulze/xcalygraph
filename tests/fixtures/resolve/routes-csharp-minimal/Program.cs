using Shop;

var builder = WebApplication.CreateBuilder(args);
var app = builder.Build();
app.UseMiddleware<Tenant>();
var api = app.MapGroup("/api").RequireAuthorization();
api.MapOrders();
app.MapGet("/health", () => "ok");
app.Run();
