use axum::{middleware, routing::{get, post}, Router};

mod orders;

#[tokio::main]
async fn main() {
    let app = Router::new()
        .route("/health", get(health))
        .nest("/api", orders::router().layer(middleware::from_fn(auth)))
        .merge(admin());
    let listener = tokio::net::TcpListener::bind("0.0.0.0:80").await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

fn admin() -> Router {
    Router::new().route("/admin/ban", post(ban))
}

fn ghosts() -> Router {
    Router::new().route("/ghost", get(health))
}

async fn health() {}
async fn ban() {}
async fn auth(request: axum::extract::Request, next: middleware::Next) -> axum::response::Response {
    next.run(request).await
}
