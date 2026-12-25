use actix_web::{guard, web, App};

pub fn app() {
    App::new()
        .default_service(web::to(lost))
        .route("/items", web::route().guard(guard::Post()).to(create));
}

async fn lost() {}
async fn create() {}
