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
fn cited_argument_pairs_the_value_with_its_recipient() -> io::Result<()> {
    let code = "class Channel:\n    def start(self, loop):\n        if self.ready:\n            loop.schedule(\n                self.retry, owner=self.handle)\n        loop.run(self.retry())\n        # loop.schedule(self.retry)\n        return lambda: loop.run(self.retry)\n";
    let text = card("flow.py:5", code, &["--exact"])?;
    for piece in [
        "pass self.retry to :4 loop.schedule :3 if self.ready:",
        "pass self.handle to :4 loop.schedule owner= :3 if self.ready:",
    ] {
        assert!(text.contains(piece), "{text}");
    }
    let edit = code.replace("loop.schedule", "loop.cancel");
    let json = card("flow.py:5", &edit, &["--json"])?;
    assert!(
        json.contains("pass self.retry to :4 loop.cancel") && !json.contains("loop.schedule"),
        "{json}"
    );
    for line in [4, 6, 7, 8] {
        let other = card(&format!("flow.py:{line}"), code, &[])?;
        assert!(!other.contains("pass self."), "{other}");
    }
    let expanded = code.replace(
        "self.retry, owner=self.handle",
        "*self.args, **self.options",
    );
    let text = card("flow.py:5", &expanded, &[])?;
    assert!(
        text.contains("pass *self.args to :4 loop.schedule")
            && text.contains("pass **self.options to :4 loop.schedule"),
        "{text}"
    );
    Ok(())
}

#[test]
fn python_suspension_keeps_pending_cleanup_distinct_from_exit() -> io::Result<()> {
    let source = "async def stream(client):\n    async with client as owner:\n        try:\n            if owner.ready:\n                yield owner\n        finally:\n            await owner.close()\n            yield\n";
    let answer = card("flow.py:5", source, &["--exact"])?;
    assert!(
        answer.contains("suspend yield owner :4 if owner.ready: | finally :6 :7 await owner.close() > async with :2 client as owner"),
        "{answer}"
    );
    let inside = card("flow.py:8", source, &["--json"])?;
    assert!(
        inside.contains("suspend yield | async with :2 client as owner"),
        "{inside}"
    );
    assert!(!inside.contains("suspend yield | finally"), "{inside}");
    let delegated = "def stream(source):\n    with source:\n        yield from source\n";
    let answer = card("stream", delegated, &[])?;
    assert!(
        answer.contains("suspend yield from source | with :2 source"),
        "{answer}"
    );
    let moved = delegated.replace("        yield", "        prepare()\n    yield");
    let outside = card("stream", &moved, &[])?;
    assert!(!outside.contains("suspend "), "{outside}");
    Ok(())
}

#[test]
fn python_state_guards_keep_refusal_order_before_a_write() -> io::Result<()> {
    let source = "class Channel:\n    def start(self):\n        if self.used:\n            raise Used()\n        if self.closed:\n            raise Closed()\n        self.used = True\n";
    let expected = "guards :3 if self.used: :4 raise Used() :5 if self.closed: :6 raise Closed() | next :7 self.used = True";
    for line in 3..=7 {
        let answer = card(&format!("flow.py:{line}"), source, &["--exact"])?;
        assert!(answer.contains(expected), "{answer}");
    }
    let changed = source.replace("if self.closed", "if not self.closed");
    let answer = card("flow.py:7", &changed, &["--json"])?;
    assert!(
        answer.contains(":5 if not self.closed:") && !answer.contains(expected),
        "{answer}"
    );
    let split = source.replace("if self.closed", "refresh()\n        if self.closed");
    let after = card("flow.py:7", &split, &[])?;
    assert!(
        after.contains("guards :6 if self.closed:") && !after.contains("self.used:"),
        "{after}"
    );
    let skipped = source.replace("raise Closed()", "log()");
    let after = card("flow.py:7", &skipped, &[])?;
    assert!(!after.contains("guards :"), "{after}");
    let commented = source.replace(
        "raise Closed()",
        &format!("# {}\n            raise Closed()", "x".repeat(256)),
    );
    let after = card("flow.py:8", &commented, &[])?;
    assert!(
        after.contains(":5 if self.closed: :7 raise Closed() | next :8"),
        "{after}"
    );
    Ok(())
}

#[test]
fn cited_handler_exits_keep_the_raise_and_its_own_predecessors() -> io::Result<()> {
    let code = "def run(action, log, cleanup):\n    try:\n        return action()\n    except LookupError as err:\n        log(err)\n        # preserve the explicit cause\n        raise ValueError() from err\n    except OSError:\n        cleanup()\n        raise\n    finally:\n        cleanup()\n        return 42\n";
    let cited = card("flow.py:7", code, &["--exact"])?;
    let first = cited
        .lines()
        .find(|line| line.starts_with("scope "))
        .unwrap_or_default();
    assert!(first.contains("raise :4 except LookupError as err: :5 log(err) :7 raise ValueError() from err | finally :11 :12 cleanup()") && !first.contains(":9 "), "{cited}");
    let other = card("flow.py:10", code, &["--json"])?;
    assert!(
        other.contains(":8 except OSError: :9 cleanup() :10 raise | finally :11")
            && !other.contains("log(err)"),
        "{other}"
    );
    let replacement = card("flow.py:13", code, &[])?;
    assert!(
        replacement.contains("return :11 finally: :12 cleanup() :13 return 42")
            && !replacement.contains("return 42 | finally :11"),
        "{replacement}"
    );
    let changed = code
        .replace("from err", "from None")
        .replace("    finally:\n        cleanup()\n        return 42\n", "");
    let suppressed = card("flow.py:7", &changed, &["--json", "--exact"])?;
    assert!(
        suppressed.contains("raise ValueError() from None") && !suppressed.contains("from err"),
        "{suppressed}"
    );
    let ordinary = card("flow.py:5", &changed, &[])?;
    assert!(!ordinary.contains("raise ValueError()"), "{ordinary}");
    Ok(())
}

#[test]
fn cited_python_branches_keep_the_operand_and_enclosing_tests() -> io::Result<()> {
    let source = "def convert(work, pairs):\n    try:\n        work()\n    except LookupError as err:\n        for kind, mapped in pairs:\n            if isinstance(err, kind):\n                raise mapped(\n                    err\n                ) from err\n            elif kind is None:\n                raise\n            else:\n                raise Other() from None\n";
    let mapped = card("flow.py:7", source, &["--exact"])?;
    assert!(
        mapped.contains("raise :4 except LookupError as err: :5 for kind, mapped in pairs: :6 if isinstance(err, kind): :7 raise mapped( :8 err :9 ) from err")
            && !mapped.contains("Other()"),
        "{mapped}"
    );
    let other = card("flow.py:13", source, &["--json", "--exact"])?;
    assert!(
        other.contains(":6 if isinstance(err, kind): :10 elif kind is None: :12 else: :13 raise Other() from None")
            && !other.contains("raise mapped("),
        "{other}"
    );
    let before = card("flow.py:3", source, &[])?;
    assert!(!before.contains("raise Other()"), "{before}");
    Ok(())
}

#[test]
fn guarded_calls_show_the_selected_argument_without_claiming_an_exit() -> io::Result<()> {
    let cleanup = "def stream():\n    try:\n        yield payload\n    finally:\n        errors = []\n        if failed:\n            errors.append(error)\n";
    let answer = card("flow.py:7", cleanup, &["--exact"])?;
    assert!(
        answer.contains("call :4 finally: :6 if failed: :7 errors.append(error)")
            && answer.contains("suspend yield payload | finally :4 :5 errors = []"),
        "{answer}"
    );
    let source = "def send(error, future, errors):\n    if error is not None:\n        if future.cancelled():\n            return\n        if future.done():\n            if not isinstance(error, Cancelled):\n                errors.append(error)\n        else:\n            future.fail(error)\n    future.fail(error)\n";
    let collected = card("flow.py:7", source, &["--exact"])?;
    assert!(
        collected.contains("call :2 if error is not None: :3 if future.cancelled(): :4 return :5 if future.done(): :6 if not isinstance(error, Cancelled): :7 errors.append(error)")
            && !collected.contains("future.fail(error)"),
        "{collected}"
    );
    let forwarded = card("flow.py:9", source, &["--json"])?;
    assert!(
        forwarded.contains(":5 if future.done(): :8 else: :9 future.fail(error)")
            && !forwarded.contains("Cancelled)"),
        "{forwarded}"
    );
    for (line, code) in [
        (10, source.to_string()),
        (7, source.replace("append(error)", "append(error.code)")),
        (7, source.replace("append(error)", "append()")),
    ] {
        let other = card(&format!("flow.py:{line}"), &code, &[])?;
        assert!(!other.contains("call :"), "{other}");
    }
    let caught = "def collect(items, errors):\n    for item in items:\n        try:\n            item.close()\n        except Error as exc:\n            errors.append(exc)\n";
    let answer = card("flow.py:6", caught, &["--exact"])?;
    assert!(
        answer.contains("call :2 for item in items: :5 except Error as exc: :6 errors.append(exc)"),
        "{answer}"
    );
    Ok(())
}

#[test]
fn protected_statements_distinguish_cleanup_from_rethrow() -> io::Result<()> {
    let source = "async def run(item, ok):\n    try:\n        try:\n            if ok:\n                await item.read()\n        except OSError as err:\n            await item.close()\n            raise err\n        else:\n            report()\n        finally:\n            record()\n    except BaseException:\n        abort()\n        raise\n";
    let answer = card("flow.py:5", source, &["--exact"])?;
    assert!(answer.contains("protected :4 if ok: | try :3 :6 except OSError as err: :7 await item.close() :8 raise err > try :2 :13 except BaseException: :14 abort() :15 raise"), "{answer}");
    for (line, arm) in [
        (7, ":6 except OSError as err:"),
        (10, ":9 else:"),
        (12, ":11 finally:"),
    ] {
        let answer = card(&format!("flow.py:{line}"), source, &["--json"])?;
        assert!(
            answer.contains(&format!("protected {arm} | try :2 :13"))
                && !answer.contains("try :3 :6"),
            "{answer}"
        );
    }
    let moved = source.replace(
        "await item.read()",
        "async def nested():\n                    await item.read()",
    );
    let nested = card("flow.py:6", &moved, &[])?;
    assert!(!nested.contains("protected "), "{nested}");
    let changed = source.replace("raise err", "return err");
    let handled = card("flow.py:5", &changed, &[])?;
    assert!(
        handled.contains(":8 return err") && !handled.contains(":8 raise err"),
        "{handled}"
    );
    let repeated = "def run(item):\n    try:\n        item.read()\n    except ValueError:\n        item.close()\n        raise\n    except OSError:\n        item.close()\n        raise\n    match item:\n        case None:\n            return\n";
    let short = card("flow.py:3", repeated, &[])?;
    assert!(
        short.contains(
            ":4 except ValueError: :5 item.close() :6 raise :7 except OSError: :8 ~:5 :9 ~:6"
        ),
        "{short}"
    );
    let outside = card("flow.py:5", repeated, &[])?;
    assert!(!outside.contains("protected "), "{outside}");
    Ok(())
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
fn returned_receiver_keeps_handler_actions_and_bare_rethrow() -> io::Result<()> {
    let code = "async def send(stream):\n    reply = await acquire()\n    try:\n        if not stream:\n            await reply.read()\n        return reply\n    except BaseException:\n        # Release before propagating.\n        await reply.close()\n        raise\n";
    let answer = card("send", code, &["--all"])?;
    let events = answer
        .lines()
        .find(|line| line.starts_with("value "))
        .unwrap_or_default();
    for piece in [
        "sites reply",
        "reply = await acquire()",
        "try: if not stream: await reply.read()",
        "try: return reply",
        "except BaseException: await reply.close()",
        "except BaseException: raise",
    ] {
        assert!(events.contains(piece), "{piece}: {answer}");
    }
    let changed = code.replace("reply.close()", "other.close()");
    assert!(!card("send", &changed, &["--all"])?.contains("sites reply"));
    let finalizer = code
        .replace("except BaseException:", "finally:")
        .replace("        raise\n", "");
    let json = card("send", &finalizer, &["--json", "--all"])?;
    assert!(json.contains("finally: await reply.close()"), "{json}");
    let annotated = code.replace("    reply =", "    reply: Reply\n    reply =");
    let answer = card("send", &annotated, &["--all"])?;
    assert!(
        answer.contains("sites reply") && !answer.contains("reply: Reply"),
        "{answer}"
    );
    let callers = format!("{code}\nasync def request():\n    return await send(False)\n");
    let selected = card("flow.py:6", &callers, &["--all"])?;
    let (before, after) = selected
        .split_once("sites reply")
        .ok_or_else(|| io::Error::other(selected.clone()))?;
    assert!(
        !before.contains("< request") && after.contains("< request"),
        "{selected}"
    );
    Ok(())
}

#[test]
fn returned_receiver_marks_partial_evidence_under_long_guards() -> io::Result<()> {
    let code = "def open_one():\n    for key in choose(\n        first, second\n    ):\n        item = acquire(key)\n        try:\n            item.start()\n            return item\n        except Error:\n            item.stop()\n            raise\n";
    let answer = card("open_one", code, &["--all"])?;
    for piece in [
        "sites item partial",
        "for :2… item = acquire(key)",
        "for :2… try: return item",
        "for :2… except Error: item.stop()",
    ] {
        assert!(answer.contains(piece), "{answer}");
    }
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
