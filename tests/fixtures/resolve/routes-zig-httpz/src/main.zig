const httpz = @import("httpz");

pub fn main() !void {
    var server = try httpz.Server(void).init(undefined, .{ .port = 80 }, {});
    var router = try server.router(.{});
    var api = router.group("/api", .{});
    api.get("/orders/:id", show, .{});
    try server.listen();
}

fn show(req: *httpz.Request, res: *httpz.Response) !void {
    _ = req.query();
    res.status = 200;
}
