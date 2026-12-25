use actix_web::{delete, get, middleware::from_fn, web, App, HttpServer};

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    HttpServer::new(|| {
        App::new().service(health).configure(orders)
    })
    .bind(("127.0.0.1", 80))?
    .run()
    .await
}

fn orders(cfg: &mut web::ServiceConfig) {
    cfg.service(
        web::scope("/api")
            .wrap(from_fn(auth))
            .service(remove)
            .service(web::resource("/orders").route(web::post().to(create))),
    );
}

#[get("/health")]
async fn health() -> &'static str { "ok" }

#[delete("/orders/{id}")]
async fn remove() -> &'static str { "" }

#[get("/ghost")]
async fn ghost() -> &'static str { "" }

async fn create() -> &'static str { "" }
async fn auth() {}
