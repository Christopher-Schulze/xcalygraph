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
        "< 1 chargeCard checkout/main.go:9? >10\n",
        "< 1 payNow web/main.go:9? >10\n",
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
