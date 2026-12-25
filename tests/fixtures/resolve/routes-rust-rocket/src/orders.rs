pub struct User;

#[get("/orders/<id>?<page>")]
pub fn show(id: u32, page: Option<u32>, user: User) -> &'static str { "" }

#[get("/ghost")]
pub fn ghost() -> &'static str { "" }
