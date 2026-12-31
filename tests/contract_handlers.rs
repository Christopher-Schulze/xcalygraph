//! Contract handler links need evidence beyond a coinciding name: a Protobuf rpc
//! requires a handler owned by a type named after the service, and a GraphQL
//! `resolve<Field>` function requires resolver evidence (an owner or a
//! resolver-named file). Exact-name OpenAPI links stay as they are.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::PathBuf;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const PROTO: &str = "syntax = \"proto3\";\n\n\
service UserService {\n  rpc GetUser (GetUserRequest) returns (GetUserResponse);\n}\n\n\
service OrderService {\n  rpc GetOrder (GetOrderRequest) returns (GetOrderResponse);\n}\n\n\
message GetUserRequest {}\nmessage GetUserResponse {}\n\
message GetOrderRequest {}\nmessage GetOrderResponse {}\n";

const GO: &str = "package example\n\n\
type NotUserService struct{}\n\n\
func (NotUserService) GetUser(req string) string { return req }\n\n\
type UnimplementedUserServiceServer struct{}\n\n\
type server struct{ UnimplementedUserServiceServer }\n\n\
func (*server) GetUser(req string) string { return req }\n\n\
type OrderServiceHandler struct{}\n\n\
func (OrderServiceHandler) GetOrder(req string) string { return req }\n\n\
// Config loader, not a GraphQL resolver.\n\
func resolveTimeout() (int, error) { return 0, nil }\n";

const GRAPHQL: &str = "type Query {\n  timeout: Int\n  user: String\n}\n";

const RESOLVERS: &str = "export function resolveUser(): string {\n  return \"\";\n}\n";

fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("contract-handlers")?);
    fs::write(fixture.0.join("api.proto"), PROTO)?;
    fs::write(fixture.0.join("main.go"), GO)?;
    fs::write(fixture.0.join("schema.graphql"), GRAPHQL)?;
    fs::write(fixture.0.join("resolvers.ts"), RESOLVERS)?;
    Ok(fixture)
}

fn api_line(root: &PathBuf, name: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(["map", "--json", "-C"])
        .arg(root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    let needle = format!("\"rel\":\"api\",\"name\":\"{name}\"");
    Ok(text
        .lines()
        .find(|line| line.contains(&needle))
        .unwrap_or_default()
        .to_owned())
}

#[test]
fn proto_handler_on_wrong_owner_gets_no_edge() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let line = api_line(&fixture.0, "UserService.GetUser")?;
    assert!(!line.is_empty(), "api line for the rpc missing");
    assert!(!line.contains("NotUserService"), "{line}");
    Ok(())
}

#[test]
fn proto_handler_on_embedding_server_keeps_edge() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let line = api_line(&fixture.0, "UserService.GetUser")?;
    assert!(line.contains("server.GetUser"), "{line}");
    Ok(())
}

#[test]
fn proto_handler_on_service_named_owner_keeps_edge() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let line = api_line(&fixture.0, "OrderService.GetOrder")?;
    assert!(line.contains("OrderServiceHandler.GetOrder"), "{line}");
    Ok(())
}

#[test]
fn graphql_resolve_prefix_without_evidence_gets_no_edge() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let line = api_line(&fixture.0, "Query.timeout")?;
    assert!(!line.is_empty(), "api line for the field missing");
    assert!(!line.contains("resolveTimeout"), "{line}");
    Ok(())
}

#[test]
fn graphql_resolve_prefix_in_resolver_file_keeps_edge() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let line = api_line(&fixture.0, "Query.user")?;
    assert!(line.contains("resolveUser"), "{line}");
    Ok(())
}

/// The generated clients of a contract are no step of their own: `impact` of a procedure names the
/// code that calls it, in every service, and a query of a `.sql` file the code behind it.
#[test]
fn impact_passes_through_generated_code() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("generated-clients")?;
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/resolve/generated-clients");
    copy(&source, &root)?;
    let ask = |args: &[&str]| -> Result<String, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(args)
            .arg("-C")
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?)
    };
    let text = ask(&["impact", "protos/shop.proto:6"])?;
    for line in [
        "< 1 chargeCard checkout/main.go:9? >10 ignores error\n",
        "< 1 payNow web/main.go:9? >10 ignores error\n",
        "! generated from it: checkout/genproto/shop_grpc.pb.go +1\n",
    ] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(!text.contains("payServiceClient"), "{text}");
    // Another package has the same service and is another contract.
    let other = ask(&["impact", "other/shop.proto:6"])?;
    assert!(!other.contains("chargeCard"), "{other}");
    // Types of the same name in two services make no client of the other one.
    let card = ask(&["show", "chargeCard"])?;
    assert!(
        card.contains("checkout/genproto") && !card.contains("web/genproto"),
        "{card}"
    );
    let column = ask(&["show", "books.isbn"])?;
    assert_eq!(
        column,
        "db/schema.sql:3 field books.isbn\nisbn text\nw query AddBook db/query.sql:6\nw addBook db/query.sql.go:13\nr query GetBook db/query.sql:3\nr getBook db/query.sql.go:7\n"
    );
    let id = ask(&["show", "books.id"])?;
    assert!(id.contains("r query GetBook db/query.sql:2\n"), "{id}");
    std::fs::remove_dir_all(root)?;
    Ok(())
}

/// A sender that is taken away and a listener that takes another event change the links after a
/// refresh as in a fresh build.
#[test]
fn messages_follow_an_edit_of_either_end() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("typed-messages")?;
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/resolve/typed-messages/php");
    copy(&source, &root)?;
    let callers = |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        let lines = text.lines().filter(|line| line.starts_with("< "));
        let names = lines.filter_map(|line| line.split(' ').nth(1));
        let mut names: Vec<String> = names.map(str::to_owned).collect();
        names.sort();
        Ok(names)
    };
    assert_eq!(
        callers("BanUser.handle")?,
        ["Users.built", "Users.called", "Users.held", "Users.made"]
    );
    assert_eq!(callers("TellAdmins.handle")?, ["Users.told"]);
    let users = root.join("app/Http/Users.php");
    let text = fs::read_to_string(&users)?;
    fs::write(
        &users,
        text.replace("BanUser::dispatch(1);", "BanUser::class;"),
    )?;
    assert_eq!(
        callers("BanUser.handle")?,
        ["Users.built", "Users.held", "Users.made"]
    );
    let listener = root.join("app/Listeners/TellAdmins.php");
    let text = fs::read_to_string(&listener)?;
    fs::write(&listener, text.replace("UserWasBanned", "UserWasFreed"))?;
    assert!(callers("TellAdmins.handle")?.is_empty());
    fs::remove_dir_all(root)?;
    Ok(())
}

/// What a call hands over types the parameter in another file, also after an edit of the call.
#[test]
fn ruby_parameters_follow_an_edit_of_their_calls() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("ruby-handed")?;
    fs::write(
        root.join("kinds.rb"),
        "class Row\n  def sell; end\nend\nclass Page\n  def sell; end\nend\n",
    )?;
    fs::write(
        root.join("shop.rb"),
        "class Shop\n  def run(item)\n    item.sell\n  end\nend\n",
    )?;
    let main = root.join("main.rb");
    fs::write(&main, "def start\n  Shop.new.run(Row.new)\nend\n")?;
    let callers = |name: &str| -> Result<bool, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?.contains("< Shop.run"))
    };
    assert_eq!((callers("Row.sell")?, callers("Page.sell")?), (true, false));
    fs::write(&main, "def start\n  Shop.new.run(Page.new)\nend\n")?;
    assert_eq!((callers("Row.sell")?, callers("Page.sell")?), (false, true));
    fs::write(&main, "def start\n  Shop.new.run(1)\nend\n")?;
    assert_eq!(
        (callers("Row.sell")?, callers("Page.sell")?),
        (false, false)
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// The same in Python, where a list hands over its items and a check knows more than the calls.
#[test]
fn python_parameters_follow_an_edit_of_their_calls() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("python-handed")?;
    fs::write(
        root.join("kinds.py"),
        "class Row:\n    def sell(self): pass\n\nclass Page:\n    def sell(self): pass\n",
    )?;
    fs::write(
        root.join("shop.py"),
        "def run(items):\n    for item in items:\n        item.sell()\n",
    )?;
    let main = root.join("main.py");
    let start = "from kinds import Page, Row\nfrom shop import run\n\ndef start():\n    run(";
    fs::write(&main, format!("{start}[Row()])\n"))?;
    let callers = |name: &str| -> Result<bool, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?.contains("< run"))
    };
    assert_eq!((callers("Row.sell")?, callers("Page.sell")?), (true, false));
    fs::write(&main, format!("{start}[Page()])\n"))?;
    assert_eq!((callers("Row.sell")?, callers("Page.sell")?), (false, true));
    fs::write(&main, format!("{start}[1])\n"))?;
    assert_eq!(
        (callers("Row.sell")?, callers("Page.sell")?),
        (false, false)
    );
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `require "block"(shop)`: a Lua module that is a function calls what another file hands to it.
#[test]
fn lua_modules_follow_an_edit_of_what_they_get() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("lua-module-arguments")?;
    for name in ["rows", "pages"] {
        fs::write(
            root.join(format!("{name}.lua")),
            format!(
                "return function()\n  local {name} = {{}}\n  function {name}.sell(a) end\n  return {name}\nend\n"
            ),
        )?;
    }
    fs::write(
        root.join("block.lua"),
        "return function(shop)\n  local block = {}\n  function block.run(a)\n    shop.sell(a)\n  end\n  return block\nend\n",
    )?;
    let main = root.join("main.lua");
    let start = |module: &str| {
        format!("local shop = {module}\nlocal block = require 'block'(shop)\nblock.run(1)\n")
    };
    let sold = || -> Result<(bool, bool), Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(["show", "block.run", "-C"])
            .arg(&root)
            .output()?;
        let text = String::from_utf8(output.stdout)?;
        Ok((
            text.contains("> sell rows.lua"),
            text.contains("> sell pages.lua"),
        ))
    };
    fs::write(&main, start("require 'rows'()"))?;
    assert_eq!(sold()?, (true, false));
    fs::write(&main, start("require 'pages'()"))?;
    assert_eq!(sold()?, (false, true));
    fs::write(&main, start("load()"))?;
    assert_eq!(sold()?, (false, false));
    fs::remove_dir_all(root)?;
    Ok(())
}

/// `from m import *` brings what `__all__` lists; an edit of the list reaches the files that import.
#[test]
fn python_star_imports_follow_an_edit_of_the_list() -> Result<(), Box<dyn Error>> {
    let root = support::exclusive_dir("python-star-list")?;
    let rows = root.join("rows.py");
    let body = "def load(): pass\ndef _open(): pass\n";
    fs::write(&rows, format!("__all__ = ['_open']\n{body}"))?;
    fs::write(
        root.join("main.py"),
        "from rows import *\n\ndef start():\n    _open()\n    load()\n",
    )?;
    let called = |name: &str| -> Result<bool, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
            .args(["show", name, "-C"])
            .arg(&root)
            .output()?;
        Ok(String::from_utf8(output.stdout)?.contains("< start"))
    };
    assert_eq!((called("_open")?, called("load")?), (true, false));
    fs::write(&rows, format!("__all__ = ['load']\n{body}"))?;
    assert_eq!((called("_open")?, called("load")?), (false, true));
    fs::write(&rows, body)?;
    assert_eq!((called("_open")?, called("load")?), (false, true));
    fs::remove_dir_all(root)?;
    Ok(())
}

fn copy(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}
