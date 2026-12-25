package demo

import io.ktor.client.HttpClient
import io.ktor.client.request.get
import io.ktor.server.routing.*

fun Route.orders() {
    route("/orders") {
        delete("/{id}") { remove() }
    }
}

fun Route.ghosts() {
    get("/ghost") { remove() }
}

suspend fun ask(client: HttpClient) { client.get("/orders") }

fun remove() {}
