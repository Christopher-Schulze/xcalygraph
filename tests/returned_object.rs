//! Source events for one returned object. Keep child writes, rebindings and
//! conditional exits distinct even with the same calls.
use super::support;
use std::fs;
use std::io;

fn card(name: &str, body: &str, flags: &[&str]) -> io::Result<String> {
    let root = support::exclusive_dir("returned-object")?;
    fs::write(root.join("flow.py"), body)?;
    let result = support::command(env!("CARGO_BIN_EXE_silphscope"), &root)
        .args(["show", name, "-C"])
        .arg(&root)
        .args(flags)
        .output()?;
    assert!(result.status.success(), "{result:?}");
    fs::remove_dir_all(root)?;
    String::from_utf8(result.stdout).map_err(io::Error::other)
}

#[test]
fn returned_object_separates_child_writes_from_rebinding() -> io::Result<()> {
    let code = "async def deliver(handler, hooks):\n    result = handler()\n    if pending(result):\n        result = await result\n    result.stream = Wrap(\n        result.stream, owner=result\n    )\n    for hook in hooks:\n        await hook(result)\n    if ready:\n        result.items[key] = data\n    else:\n        result.close()\n    def inner():\n        result = other()\n        return result\n    return result\n";
    let answer = card("deliver", code, &["--all"])?;
    let event = answer
        .lines()
        .find(|line| line.starts_with("value "))
        .unwrap_or_default();
    for piece in [
        "result = handler()",
        "if pending(result)",
        "result = await result",
        "result.stream = Wrap(",
        "owner=result",
        "for hook in hooks",
        "await hook(result)",
        "result.items[key] = data",
        "unless ready: result.close()",
        "return result",
    ] {
        assert!(event.contains(piece), "{piece}: {answer}");
    }
    assert!(!event.contains("other()"), "{answer}");
    let swapped = code.replace("result.stream =", "result =");
    let json = card("deliver", &swapped, &["--json", "--all", "--exact"])?;
    assert!(
        json.contains("result = Wrap(") && !json.contains("result.stream = Wrap("),
        "{json}"
    );
    assert!(!card("deliver", code, &[])?.contains("value "), "{answer}");
    Ok(())
}

#[test]
fn raised_object_keeps_bypasses_and_rejects_an_equal_sibling() -> io::Result<()> {
    let code = "class Reply:\n    def check(self, other):\n        if self.closed:\n            raise Closed()\n        if self.ok:\n            return self\n        raise Failure(response=self)\n";
    let answer = card("Reply.check", code, &["--all"])?;
    for piece in [
        "if self.closed",
        "raise Closed()",
        "if self.ok",
        "return self",
        "raise Failure(response=self)",
    ] {
        assert!(
            answer
                .lines()
                .any(|l| l.starts_with("value ") && l.contains(piece)),
            "{answer}"
        );
    }
    let different = card(
        "Reply.check",
        &code.replace("response=self", "response=other"),
        &["--all"],
    )?;
    assert!(!different.contains("response=self"), "{different}");
    Ok(())
}
