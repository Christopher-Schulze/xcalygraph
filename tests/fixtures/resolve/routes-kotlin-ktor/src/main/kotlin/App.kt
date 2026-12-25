package demo

import io.ktor.server.application.*
import io.ktor.server.auth.*
import io.ktor.server.routing.*

fun Application.module() {
    routing {
        route("/api") {
            orders()
            authenticate("jwt") {
                get("/me") { me() }
            }
        }
    }
}

fun me() {}
