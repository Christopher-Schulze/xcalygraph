use axum::{routing::get, Router};

pub fn router() -> Router {
    Router::new().route("/orders/{id}", get(show).delete(remove))
}

async fn show() {}
async fn remove() {}
