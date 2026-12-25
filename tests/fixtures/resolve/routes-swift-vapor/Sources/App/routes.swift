import Vapor

func routes(_ app: Application) throws {
    app.get("health") { req in "ok" }
    try app.grouped("api").grouped(Auth()).register(collection: OrderController())
}

struct Auth: AsyncMiddleware {
    func respond(to request: Request, chainingTo next: AsyncResponder) async throws -> Response {
        try await next.respond(to: request)
    }
}
