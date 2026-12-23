//! Go member calls follow embedding: shallowest unique depth wins, a field at a
//! shallower depth shadows deeper methods, same-depth ambiguity resolves to
//! nothing, and promoted methods satisfy interfaces.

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

const SOURCE: &str = "package example\n\
type Base struct{}\nfunc (Base) Run() {}\nfunc (Base) Deep() {}\n\
type L1 struct{ Base }\ntype L2 struct{ L1 }\n\
func UseL2(x L2) { x.Run(); x.Deep() }\n\
type MidF struct { Run func(); Base }\ntype TopF struct{ MidF }\n\
func UseTopF(x TopF) { x.Run() }\n\
type AmbA struct{}\nfunc (AmbA) Both() {}\n\
type AmbB struct{}\nfunc (AmbB) Both() {}\n\
type Amb struct { AmbA; AmbB }\n\
func UseAmb(x Amb) { x.Both() }\n\
type Iface interface{ Run() }\ntype Impl struct{ Base }\nvar _ Iface = Impl{}\n\
type PtrBase struct{}\nfunc (*PtrBase) PRun() {}\ntype HasPtr struct{ *PtrBase }\n\
func UsePtr(x HasPtr) { x.PRun() }\n\
type PBase struct{}\nfunc (*PBase) VRun() {}\ntype HasVal struct{ PBase }\n\
func UseValPtr(x HasVal) { x.VRun() }\n";

fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("go-promoted-methods")?);
    fs::write(fixture.0.join("main.go"), SOURCE)?;
    Ok(fixture)
}

fn show(root: &PathBuf, name: &str) -> Result<String, Box<dyn Error>> {
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), root)
        .args(["show", name, "--json", "--all", "-C"])
        .arg(root)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[test]
fn promoted_methods_resolve_through_multiple_embedding_levels() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let out = show(&fixture.0, "UseL2")?;
    assert!(out.contains("Base.Run"), "{out}");
    assert!(out.contains("Base.Deep"), "{out}");
    Ok(())
}

#[test]
fn field_at_shallower_depth_shadows_promoted_method() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let out = show(&fixture.0, "UseTopF")?;
    assert!(!out.contains("Base.Run"), "{out}");
    Ok(())
}

#[test]
fn ambiguous_same_depth_promotion_resolves_to_nothing() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let out = show(&fixture.0, "UseAmb")?;
    assert!(!out.contains("AmbA.Both"), "{out}");
    assert!(!out.contains("AmbB.Both"), "{out}");
    Ok(())
}

#[test]
fn promoted_methods_satisfy_interfaces() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let out = show(&fixture.0, "Iface")?;
    assert!(
        out.contains("\"kind\":\"implements\",\"name\":\"Impl\""),
        "{out}"
    );
    Ok(())
}

#[test]
fn pointer_embedding_and_pointer_receiver_controls() -> Result<(), Box<dyn Error>> {
    let fixture = fixture()?;
    let ptr = show(&fixture.0, "UsePtr")?;
    assert!(ptr.contains("PtrBase.PRun"), "{ptr}");
    let val = show(&fixture.0, "UseValPtr")?;
    assert!(val.contains("PBase.VRun"), "{val}");
    Ok(())
}
