#[macro_use]
extern crate rocket;

mod orders;

#[catch(404)]
fn not_found() -> &'static str { "" }

#[launch]
fn rocket() -> _ {
    rocket::build()
        .mount("/api", routes![orders::show])
        .register("/", catchers![not_found])
}
