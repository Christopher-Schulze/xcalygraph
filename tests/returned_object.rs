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
fn python_exits_keep_inner_cleanup_first_and_skip_sibling_scopes() -> io::Result<()> {
    let code = "async def run(lock, pool, ok):\n    if not ok:\n        return\n    async with lock, pool as p:\n        try:\n            if ok:\n                return p\n            def inner():\n                raise ValueError\n        finally:\n            await p.reset()\n            raise RuntimeError\n    return None\n";
    let answer = card("run", code, &[])?;
    let scopes: Vec<_> = answer.lines().filter(|l| l.starts_with("scope ")).collect();
    assert_eq!(scopes.len(), 2, "{answer}");
    assert!(scopes[0].contains(":7+") && scopes[0].contains("return :6 if ok: | finally :10 :11 await p.reset() > async with :4 pool as p > async with :4 lock"), "{answer}");
    assert!(
        scopes[1].contains(":12+")
            && scopes[1].contains("raise | async with :4 pool as p > async with :4 lock")
            && !scopes[1].contains("finally"),
        "{answer}"
    );
    let reversed = code
        .replace("lock, pool as p", "pool as p, lock")
        .replace("if ok:", "if not ok:");
    let json = card("run", &reversed, &["--json", "--exact"])?;
    assert!(
        json.contains("return :6 if not ok:")
            && json.contains("async with :4 lock > async with :4 pool as p"),
        "{json}"
    );
    let outer = "def run(lock):\n    try:\n        with lock:\n            return 1\n    finally:\n        finish()\n";
    let answer = card("run", outer, &["--all"])?;
    assert!(
        answer.contains("return | with :3 lock > finally :5 :6 finish()"),
        "{answer}"
    );
    let shared=outer.replace("return 1", "if lock.ready:  # protect the fast path\n                return 1\n            raise LookupError");
    let answer = card("run", &shared, &[])?;
    assert!(
        answer.contains("return :4 if lock.ready: | with :3 lock > finally :7 :8 finish()")
            && answer.contains("raise | :3 > finally :7"),
        "{answer}"
    );
    Ok(())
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
