import Vapor

struct OrderController: RouteCollection {
    func boot(routes: RoutesBuilder) throws {
        let orders = routes.grouped("orders")
        orders.group(":id") { order in
            order.delete(use: remove)
        }
    }

    func remove(req: Request) async throws -> HTTPStatus { .ok }
}
