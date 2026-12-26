//! Callback values at module scope remain uses, without fabricated invocation edges.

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

#[test]
fn block_defers_stop_at_the_selected_exit_and_callable() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("block-defer")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let zig = r#"fn run(ok: bool) !void {
    if (!ok) return;
    defer finish();
    {
        errdefer rollback();
        try work();
    }
    return;
}"#;
    let swift = r#"func run(_ ok: Bool) throws -> Int {
    defer { finish() }
    let f = {
        return 2
    }
    if ok {
        defer { commit() }
        return f()
    }
    throw Failure.stop
}"#;
    fs::write(root.join("job.zig"), zig)?;
    fs::write(root.join("job.swift"), swift)?;
    let show = |name: &str| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", name, "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let work = show("job.zig:6")?;
    let inner = show("job.swift:8")?;
    assert!(
        work.contains("try | errdefer :5 rollback(); > defer :3 finish();"),
        "{work}"
    );
    assert!(
        inner.contains("return | defer :7 { commit() } > defer :2 { finish() }"),
        "{inner}"
    );
    let last = show("job.zig:8")?;
    assert!(
        last.contains("return | defer :3 finish();") && !last.contains("errdefer"),
        "{last}"
    );
    let thrown = show("job.swift:10")?;
    assert!(
        thrown.contains("throw | defer :2 { finish() }") && !thrown.contains("defer :7"),
        "{thrown}"
    );
    for selector in ["job.zig:2", "job.swift:4"] {
        let negative = show(selector)?;
        assert!(
            !negative.lines().any(|row| row.starts_with("scope ")),
            "{negative}"
        );
    }
    let updated = zig.replace(
        "errdefer rollback();",
        "errdefer {\n            rollback();\n            release();\n        }",
    );
    fs::write(root.join("job.zig"), updated)?;
    let changed = show("job.zig:9")?;
    assert!(
        changed.contains("errdefer :5 { :6 rollback(); :7 release(); :8 } > defer :3 finish();"),
        "{changed}"
    );
    let conditional = swift.replace(
        "defer { finish() }",
        "defer { always() }\n    #if DEBUG\n    defer { finish() }\n    #endif",
    );
    fs::write(root.join("job.swift"), conditional)?;
    let guarded = show("job.swift:13")?;
    assert!(
        guarded.contains("throw | defer :2 { always() }") && !guarded.contains("defer :4"),
        "{guarded}"
    );
    Ok(())
}

#[test]
fn lisp_cleanup_separates_templates_and_branch_arms() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("lisp-cleanup")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("job.lisp"),
        r#"(defun run (ok)
  '(unwind-protect (ignored) (wrong))
  (quote (unwind-protect x y))
  (if ok
      (cl:UNWIND-PROTECT ; protected form follows
          (work)
        (close-a) (close-b))
      (unwind-protect (fail) (undo))))
(defmacro later (x)
  `(unwind-protect ,x (finish)))
(defun test ()
  (unwind-protect (work) #+sbcl (finish))
  (custom:unwind-protect (work) (wrong)))"#,
    )?;
    for (line, want) in [
        (2, ""),
        (3, ""),
        (
            5,
            "unwind-protect :6 (work) | cleanup :7 (close-a) :7 (close-b) | if :4 ok",
        ),
        (
            8,
            "unwind-protect :8 (fail) | cleanup :8 (undo) | else :4 ok",
        ),
        (10, "template unwind-protect :10 ,x | cleanup :10 (finish)"),
        (12, "unwind-protect :12 (work) | cleanup ?"),
        (13, ""),
    ] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.lisp:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).map_err(std::io::Error::other)?;
        let mut rows = text.lines().filter(|r| r.starts_with("scope "));
        let row = rows.next().unwrap_or_default();
        assert_eq!(row.is_empty(), want.is_empty(), "{text}");
        assert!(row.ends_with(want) && rows.next().is_none(), "{text}");
    }
    Ok(())
}

#[test]
fn r_exit_modes_keep_only_same_block_predecessors() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("r-exit")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("job.R"),
        r#"run <- function(flag) {
  on.exit(first())
  later <- function() { on.exit(nested()) }
  base::on.exit(second(), TRUE)
  on.exit(after = FALSE, expr = third(), add = TRUE)
  if (flag) {
    on.exit()
  } else {
    on.exit(other(), add = flag)
  }
  obj$on.exit(decoy())
  on.exit(dynamic(), TRUE, F)
  on.exit(..., add = TRUE)
  on.exit(, TRUE)
  on.exit(cleanup(), add = TRUE, add = FALSE)
  if ({ on.exit(close()); TRUE }) work()
}"#,
    )?;
    for (line, want, avoid) in [
        (3, "on.exit replace block :3", "prior"),
        (5, "on.exit prepend block :1", "nested"),
        (7, "on.exit clear block :6", "prior"),
        (9, "on.exit mode? block :8", "prior"),
        (11, "", "scope "),
        (12, "on.exit mode? block :1", "prior :11"),
        (13, "on.exit mode? block :1", "prior :11"),
        (14, "on.exit mode? block :1", "prior :11"),
        (15, "on.exit mode? block :1", "prior :11"),
        (16, "on.exit replace block :16", "| if"),
    ] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.R:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).map_err(std::io::Error::other)?;
        let mut rows = text.lines().filter(|r| r.starts_with("scope "));
        if want.is_empty() {
            assert!(rows.next().is_none(), "{text}");
            continue;
        }
        let row = rows
            .next()
            .ok_or_else(|| std::io::Error::other(text.clone()))?;
        assert!(
            row.contains(want) && !row.contains(avoid) && rows.next().is_none(),
            "{text}"
        );
        if line == 5 {
            assert!(
                row.contains("prior :4 append second()")
                    && row.contains("prior :2 replace first()"),
                "{text}"
            );
        }
        if line == 9 {
            assert!(row.contains("| else :6 flag"), "{text}");
        }
    }
    Ok(())
}

#[test]
fn after_distinguishes_cleanup_from_receive_timeout() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("after")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("job.erl"),
        r#"-module(job).
run(T) ->
    try
        receive ok -> ok
        after T -> cancel() end
    after
        release()
    end.
"#,
    )?;
    fs::write(
        root.join("job.ex"),
        r#"defmodule Job do
  def run(t) do
    receive after: (t -> cancel())
    try do
      work()
    after
      unlock()
    end
  after
    release()
  end
  def text, do: "receive after: (0 -> fake())"
end"#,
    )?;
    for (path, want) in [
        ("job.erl:3", "try :3 after :6 :7 release()"),
        ("job.erl:6", "try :3 after :6 :7 release()"),
        (
            "job.erl:4",
            "receive :4 after :5 timeout :5 T -> :5 cancel()",
        ),
        (
            "job.erl:5",
            "receive :4 after :5 timeout :5 T -> :5 cancel()",
        ),
        ("job.ex:2", "def :2 after :9 :10 release()"),
        (
            "job.ex:3",
            "receive :3 after :3 timeout :3 t -> :3 cancel()",
        ),
        ("job.ex:6", "try :4 after :6 :7 unlock()"),
        ("job.ex:12", ""),
    ] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", path, "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).map_err(std::io::Error::other)?;
        let mut rows = text.lines().filter(|row| row.starts_with("scope "));
        if !want.is_empty() {
            assert!(
                rows.next().is_some_and(|r| r.ends_with(want)),
                "{path}: {text}"
            );
        }
        assert!(rows.next().is_none(), "{path}: {text}");
    }
    Ok(())
}

#[test]
fn finalizers_pair_both_ends_and_stop_at_nested_functions() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("paired-finally")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let show = |target: &str| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", target, "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    fs::write(
        root.join("Job.scala"),
        "object Job {\n  def run() = try {\n    try work()\n    finally inner()\n  } finally outer()\n}\n",
    )?;
    fs::write(
        root.join("Job.kt"),
        "fun run() {\n  try {\n    later {\n      try { work() }\n      finally { inner() }\n    }\n  } finally { outer() }\n}\n",
    )?;
    fs::write(
        root.join("Job.groovy"),
        "class Job {\n  def run() {\n    try { work() } finally { clean() }\n  }\n}\n",
    )?;
    fs::write(
        root.join("Job.m"),
        r#"#import <Foundation/Foundation.h>
void run(BOOL ok) {
    @try {
        void (^delayed)(void) = ^{
            @try { work(); } @finally { later(); }
        };
        @try { delayed(); }
        @catch (id e) { report(e); }
        @finally { if (ok) { unlock(); } }
    } @finally {
        @try { finish(); } @finally { closeAll(); }
    }
}"#,
    )?;
    for (line, action) in [(5, "later();"), (11, "closeAll();")] {
        let answer = show(&format!("Job.m:{line}"))?;
        assert_eq!(answer.matches("scope ").count(), 1, "{answer}");
        assert!(
            answer.contains(action) && !answer.contains("> try :3"),
            "{answer}"
        );
    }
    for line in [7, 9] {
        let answer = show(&format!("Job.m:{line}"))?;
        assert!(
            answer.contains("try :7 finally :9 :9 if (ok) :9 unlock(); > try :3 finally :10"),
            "{answer}"
        );
    }
    fs::write(
        root.join("Job.vb"),
        r#"Module Job
    Sub Run()
        tRy
            Try : Work() : Finally : Restore() : End Try
        Catch ex As Exception
            Report(ex)
        FINALLY
            ' comment
            Release()
        End Try
        [Try]() : [Finally]()
        REM Try : Finally
        Dim text = "Try : Finally"
    End Sub
End Module"#,
    )?;
    fs::write(
        root.join("Job.cls"),
        r#"public class Job {
    public void run() {
        TrY { work(); }
        catch (Exception ex) { report(ex); }
        FINALLY { release(); }
        String text = 'try { fake(); } finally { fake(); }';
        // try {} finally { wrong(); }
    }
}"#,
    )?;
    for (name, want) in [
        ("Job.vb:3", "try :3 finally :7 :9 Release()"),
        ("Job.vb:4", "try :4 finally :4 :4 Restore()"),
        ("Job.vb:7", "try :3 finally :7 :9 Release()"),
        ("Job.cls:3", "try :3 finally :5 :5 release();"),
        ("Job.cls:5", "try :3 finally :5 :5 release();"),
    ] {
        let answer = show(name)?;
        assert_eq!(answer.matches("scope ").count(), 1, "{answer}");
        assert!(answer.contains(want), "{answer}");
    }
    for name in [
        "Job.vb:11",
        "Job.vb:12",
        "Job.vb:13",
        "Job.cls:6",
        "Job.cls:7",
    ] {
        let answer = show(name)?;
        assert!(!answer.contains("scope "), "{answer}");
    }
    let boundaries = [
        (
            "Escaped",
            "Try\nWork()\nFinally\n[Close]()\nEnd Try",
            5,
            "try :3 finally :5 :6 [Close]()",
        ),
        (
            "Xml",
            "Dim text = <root>\nTry\nFinally\nfake()\nEnd Try\n</root>",
            4,
            "",
        ),
        ("Partial", "Try\nWork()\nFinally\nClose()", 3, ""),
        (
            "Conditional",
            "#If FEATURE Then\nTry\nWork()\n#Else\nOther()\n#End If\nFinally\nClose()\nEnd Try",
            4,
            "",
        ),
    ];
    for (name, body, _, _) in boundaries {
        fs::write(
            root.join(format!("{name}.vb")),
            format!("Module {name}\nSub Run()\n{body}\nEnd Sub\nEnd Module\n"),
        )?;
    }
    for (name, _, line, want) in boundaries {
        let answer = show(&format!("{name}.vb:{line}"))?;
        let scope = answer
            .lines()
            .find(|row| row.starts_with("scope "))
            .unwrap_or_default();
        assert_eq!(scope.is_empty(), want.is_empty(), "{answer}");
        assert!(scope.ends_with(want), "{answer}");
    }
    for line in [3, 4] {
        let answer = show(&format!("Job.scala:{line}"))?;
        assert!(
            answer.contains("try :3 finally :4 :4 inner() > try :2 finally :5 :5 outer()"),
            "{answer}"
        );
    }
    let nested = show("Job.kt:5")?;
    assert!(
        nested.contains("try :4 finally :5 :5 inner()") && !nested.contains("> try :2"),
        "{nested}"
    );
    let flat = show("Job.groovy:3")?;
    assert_eq!(
        flat.matches("try :3 finally :3 :3 clean()").count(),
        1,
        "{flat}"
    );
    let literals = r#"def run() {
    def script = '''
        try { work() } finally { fake() }
    '''
    def pattern = /try { one() } finally { fake() }/
    // try { two() } finally { fake() }
    try { work() } catch (Exception ex) { log(ex) }
    finally { release() }
}"#;
    fs::write(root.join("Literal.groovy"), literals)?;
    for line in [3, 5, 6] {
        let answer = show(&format!("Literal.groovy:{line}"))?;
        assert!(
            !answer.lines().any(|row| row.starts_with("scope ")),
            "{answer}"
        );
    }
    let valid = show("Literal.groovy:8")?;
    assert!(valid.contains("try :7 finally :8 :8 release()"), "{valid}");
    fs::write(
        root.join("Nested.groovy"),
        r#"def text = "${"try { run() } finally { fake() }"}"
try { run() } finally { release() }"#,
    )?;
    let string = show("Nested.groovy:1")?;
    assert!(
        !string.lines().any(|row| row.starts_with("scope ")),
        "{string}"
    );
    let real = show("Nested.groovy:2")?;
    assert!(real.contains("try :2 finally :2 :2 release()"), "{real}");
    fs::write(
        root.join("Broken.groovy"),
        "try { run() } finally { if (ready) { clean() }",
    )?;
    let broken = show("Broken.groovy:1")?;
    assert!(
        !broken.lines().any(|row| row.starts_with("scope ")),
        "{broken}"
    );
    fs::write(
        root.join("Lock.kt"),
        "fun guarded() {\n  try { run() } finally {\n    @Suppress(\"INVISIBLE_MEMBER\")\n    release()\n  }\n}\n",
    )?;
    let annotated = show("Lock.kt:2")?;
    assert!(
        annotated.contains("try :2 finally :2 :4 release()"),
        "{annotated}"
    );
    fs::write(
        root.join("Job.pas"),
        r#"program Job;
begin
  Try
    try
      Work;
    finally
      Unlock;
    end;
  Finally
    try WaitFor;
    finally Free; end;
  end;
  try Work; except Recover; end;
  try Work; finally end;
  try
    Value := {$IFDEF FPC}Obj.AsJSON{$ELSE}Obj.ToJSON{$ENDIF};
  finally
    {$IFDEF FPC}Obj.Free;{$ENDIF}
  end;
end."#,
    )?;
    for line in [4, 6] {
        let nested = show(&format!("Job.pas:{line}"))?;
        assert!(
            nested.contains("try :4 finally :6 :7 Unlock")
                && nested.contains(" > try :3 finally :9 :10 try"),
            "{nested}"
        );
    }
    let active = show("Job.pas:11")?;
    assert!(
        active.contains("try :10 finally :11 :11 Free") && !active.contains("> try :3"),
        "{active}"
    );
    let handler = show("Job.pas:13")?;
    assert!(
        !handler.lines().any(|row| row.starts_with("scope ")),
        "{handler}"
    );
    let empty = show("Job.pas:14")?;
    assert!(empty.contains("try :14 finally :14 empty"), "{empty}");
    let conditional = show("Job.pas:15")?;
    assert!(
        conditional.contains("try :15 finally :17 :18 {$IFDEF FPC} :18 Obj.Free"),
        "{conditional}"
    );
    fs::write(
        root.join("Guard.pas"),
        r#"program Guard;
begin
  try
    try
      try Work;
      finally Done; end;
    except
      on E: Exception do
      begin
        if not E.InheritsFrom(Interrupted) then
          raise;
      end;
    end;
  finally Release; end;
end."#,
    )?;
    let reraised = show("Guard.pas:5")?;
    assert!(
        reraised.contains("try :5 finally :6 :6 Done; > try :3 finally :14 :14 Release"),
        "{reraised}"
    );
    fs::write(
        root.join("job.jl"),
        r#"function run()
    try
        later(x)::Int = try
            work(x)
        finally
            inner()
        end
        invoke() do
            try consume() finally finish() end
        end
        try
            submit()
        finally
            release()
        catch
            try recover() finally rollback() end
        end
    finally
        outer()
    end
end"#,
    )?;
    for (line, want) in [
        (3, "try :3 finally :5 :6 inner()"),
        (9, "try :9 finally :9 :9 finish()"),
    ] {
        let callback = show(&format!("job.jl:{line}"))?;
        assert!(
            callback.contains(want) && !callback.contains("> try :2"),
            "{callback}"
        );
    }
    let caught = show("job.jl:16")?;
    assert!(caught.contains("try :16 finally :16 :16 rollback() > try :11 finally :13 :14 release() > try :2 finally :18 :19 outer()"), "{caught}");
    fs::write(
        root.join("broken.jl"),
        "function incomplete()\n    try\n        work()\n    finally\n        close()\n",
    )?;
    let broken = show("broken.jl:4")?;
    assert!(
        broken.contains("! broken.jl:4 cleanup unknown (parse error)")
            && !broken.contains("scope broken.jl"),
        "{broken}"
    );
    Ok(())
}

#[test]
fn dart_finalizers_distinguish_typed_handlers_and_callbacks() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("dart-finally")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = r#"Future<int> fetch(Client client) async {
  try {
    client.listen(() {
      return;
    });
    if (client.ready) return await client.read();
    throw StateError('closed');
  } on StateError catch (error) {
    rethrow;
  } on Exception {
    return -1;
  } finally {
    await client.close();
    if (client.owner case final owner?) { owner.release(); }
  }
}"#;
    fs::write(root.join("job.dart"), code)?;
    let show = |line: u32| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.dart:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let result = show(6)?;
    assert!(result.contains("return await handler :8 handler :10 if :6 (client.ready) | try :2 finally :12 :13 await client.close();"), "{result}");
    assert!(
        result.contains(":14 if (client.owner case final owner?) :14 owner.release();"),
        "{result}"
    );
    assert!(show(7)?.contains("throw handler :8 handler :10 | try :2 finally :12"));
    assert!(show(9)?.contains("rethrow catch :8 | try :2 finally :12"));
    assert!(show(11)?.contains("return catch :10 | try :2 finally :12"));
    assert!(!show(4)?.contains("scope "));
    Ok(())
}

#[test]
fn php_finally_excludes_nested_functions_and_keeps_elseif() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("php-finally")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = r#"<?php
function run($file, $ok, $retry) {
    try {
        $read = function() use ($file) {
            return fread($file, 1);
        };
        if ($ok) {
            return $read();
        } elseif ($retry) {
            throw new Exception();
        } else {
            return null;
        }
    } finally {
        if (is_resource($file)) {
            fclose($file);
        }
    }
}"#;
    fs::write(root.join("job.php"), code)?;
    let show = |line: u32| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.php:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let raised = show(10)?;
    assert!(raised.contains("throw unless :7 ($ok) if :9 ($retry) | try :3 finally :14 :15 if (is_resource($file)) :16 fclose($file);"), "{raised}");
    let other = show(12)?;
    assert!(
        other.contains("return unless :7 ($ok) unless :9 ($retry) | try :3"),
        "{other}"
    );
    let nested = show(5)?;
    assert!(
        !nested.lines().any(|row| row.starts_with("scope ")),
        "{nested}"
    );
    Ok(())
}

#[test]
fn csharp_using_tracks_scope_without_crossing_callbacks() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("using-scope")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = r#"using System;
using System.Threading.Tasks;
class Job {
    async Task<int> Run(IDisposable a, IAsyncDisposable b, bool ok) {
        using var outer = a;
        try {
            await using (var inner = b) {
                Func<int> callback = () => {
                    return 2;
                };
                int Local() {
                    return 3;
                }
                if (ok) return callback();
            }
        } finally {
            Console.WriteLine(ok);
        }
        return 0;
    }
}"#;
    fs::write(root.join("Job.cs"), code)?;
    let show = |line: u32| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("Job.cs:{line}"), "--exact", "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let inside = show(14)?;
    assert!(inside.contains("return if :14 ok | await using :7 var inner = b > try :6 finally :16 :17 Console.WriteLine(ok); > using :5 var outer = a"), "{inside}");
    for line in [5, 9, 12] {
        let outside = show(line)?;
        assert!(!outside.contains(r#""t":"scope""#), "{outside}");
    }
    for line in [17, 19] {
        let outer = show(line)?;
        assert!(
            outer.contains("using :5 var outer = a")
                && !outer.contains("using :7")
                && !outer.contains("finally :16"),
            "{outer}"
        );
    }
    Ok(())
}

#[test]
fn ruby_ensure_keeps_the_handoff_guard_and_skips_callbacks() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("ruby-ensure")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = "def run(lock)\n  lock.acquire\n  begin\n    value = fetch\n    sent = handoff(value) do\n      lock.release\n    end\n  ensure\n    lock.release unless sent\n  end\nend\n";
    let show = |source: &str, line: u32| -> std::io::Result<String> {
        fs::write(root.join("job.rb"), source)?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.rb:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let inside = show(code, 4)?;
    assert!(inside.contains("before :2 lock.acquire | value = fetch | last :5 sent = handoff(value) do… | ensure :8 :9 lock.release unless sent"), "{inside}");
    for line in [2, 6, 9] {
        let outside = show(code, line)?;
        assert!(
            !outside.lines().any(|row| row.starts_with("scope ")),
            "{outside}"
        );
    }
    let flipped = show(&code.replace("unless sent", "if sent"), 5)?;
    assert!(
        flipped.contains("ensure :8 :9 lock.release if sent") && !flipped.contains("unless sent"),
        "{flipped}"
    );
    let guarded = "def run(lock)\n  if block_given?\n    begin\n      yield lock\n    ensure\n      unless lock.closed?\n        lock.release\n      end\n    end\n  else\n    lock\n  end\nend\n";
    let active = show(guarded, 4)?;
    assert!(active.contains("if :2 block_given? | yield lock | ensure :5 :6 unless lock.closed?… then :7 lock.release"), "{active}");
    let bypass = show(guarded, 11)?;
    assert!(
        !bypass.lines().any(|row| row.starts_with("scope ")),
        "{bypass}"
    );
    Ok(())
}

#[test]
fn cpp_return_keeps_enclosing_declarations_in_reverse_order() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("cpp-return")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = r#"struct Guard { explicit Guard(int*); ~Guard(); };
int run(int* p) {
    Guard outer(p);
    static Guard shared(p);
    { Guard sibling(p); }
    Guard function(); Guard prototype(int value);
    auto callback = [] { return 0; };
    if (p) {
        Guard inner{p};
        return 1;
    }
    return 2;
}"#;
    let show = |source: &str, line: u32| -> std::io::Result<String> {
        fs::write(root.join("job.cpp"), source)?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("job.cpp:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        let card = String::from_utf8(output.stdout).map_err(std::io::Error::other)?;
        Ok(card
            .lines()
            .find(|row| row.starts_with("scope "))
            .unwrap_or_default()
            .to_owned())
    };
    let nested = show(code, 10)?;
    assert!(
        nested.ends_with("return if :8 (p) | decl :9 Guard inner{p}; > decl :3 Guard outer(p);"),
        "{nested}"
    );
    assert!(show(code, 12)?.ends_with("return | decl :3 Guard outer(p);"));
    assert!(show(code, 7)?.is_empty());
    let changed = show(&code.replace("Guard inner{p};", "{ Guard inner{p}; }"), 10)?;
    assert!(
        changed.ends_with("return if :8 (p) | decl :3 Guard outer(p);"),
        "{changed}"
    );
    Ok(())
}

#[test]
fn c_jumps_keep_their_own_label_and_guard() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("c-jumps")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let path = root.join("job.c");
    let code = r#"int first(void) { done: return 0; }
int run(int valid) {
    if (valid) return 1;
    else goto done;
    /* done: return 2; */
retry:
    return run(1);
done:
    /* restore */
    valid = 0;
    return valid;
}"#;
    let show = |source: &str| -> std::io::Result<String> {
        fs::write(&path, source)?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", "job.c:4", "--exact", "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let done = show(code)?;
    assert!(
        done.contains("goto done unless :3 (valid) | label :8 :10 valid = 0; :11 return valid;"),
        "{done}"
    );
    let wrapped = show(&code.replace(
        "if (valid) return 1;\n    else",
        "if (valid\n        == -1)",
    ))?;
    assert!(
        wrapped.contains("goto done if :3 (valid == -1) | label :8"),
        "{wrapped}"
    );
    let retry = show(&code.replace("goto done", "goto retry"))?;
    assert!(
        retry.contains("goto retry unless :3 (valid) | label :6 :7 return run(1);")
            && !retry.contains("label :8"),
        "{retry}"
    );
    for changed in [
        code.replace("goto done", "goto missing"),
        code.replace("retry:", "done:"),
    ] {
        let ambiguous = show(&changed)?;
        assert!(!ambiguous.contains(r#""t":"scope""#), "{ambiguous}");
    }
    Ok(())
}

#[test]
fn java_resources_belong_only_to_the_protected_body() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("java-resources")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let source = r#"class Job {
  int run(boolean ok, AutoCloseable first, AutoCloseable second) throws Exception {
    try (first; second) {
      Runnable nested = () -> { return; };
      if (ok) return 1;
      throw new Exception();
    } catch (Exception e) {
      throw e;
    } finally /* restore */ {
      // reset
      System.gc();
    }
  }
}"#;
    let show = |code: &str, line: u32, format: &str| -> std::io::Result<String> {
        fs::write(root.join("Job.java"), code)?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", &format!("Job.java:{line}"), format, "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let body = show(source, 5, "--exact")?;
    assert!(body.contains("return handler :7 if :5 (ok) | try :3 resource :3 second > try :3 resource :3 first > try :3 finally :9 :11 System.gc();"), "{body}");
    let catch = show(source, 8, "--json")?;
    assert!(
        catch.contains("throw catch :7 | try :3 finally :9") && !catch.contains("resource :3"),
        "{catch}"
    );
    let nested = show(source, 4, "--exact")?;
    assert!(
        !nested.lines().any(|line| line.starts_with("scope ")),
        "{nested}"
    );
    let predicate = show(
        &source.replace(
            "if (ok)",
            "if (switch (ok ? 1 : 0) { case 1 -> throw new Exception(); default -> false; })",
        ),
        5,
        "--exact",
    )?;
    assert!(
        predicate.contains("throw handler :7 | try :3 resource"),
        "{predicate}"
    );
    let changed = show(
        &source.replace("first; second", "second; first"),
        6,
        "--json",
    )?;
    assert!(
        changed.contains("throw handler :7 | try :3 resource :3 first > try :3 resource :3 second"),
        "{changed}"
    );
    Ok(())
}

#[test]
fn cited_exits_bind_finalizers_to_the_current_frame() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("cited-finally")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let code = "export async function run(ok, work) {\n  try {\n    const inner = () => { return work() }\n    try {\n      if (ok) return (await work())\n      else return inner()\n    } catch (e) {\n      throw e\n    } finally {\n      if (!ok) return recover()\n    }\n  } finally {\n    cleanup()\n    restore()\n  }\n}\n";
    for path in ["run.ts", "job.js"] {
        let show = |source: &str, line: u32, flags: &[&str]| -> std::io::Result<String> {
            fs::write(root.join(path), source)?;
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
                .args(["show", &format!("{path}:{line}"), "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(fixture.0.join("index"))
                .args(flags)
                .output()?;
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).map_err(std::io::Error::other)
        };
        let first = show(code, 5, &["--exact"])?;
        assert!(first.contains("return await handler :7 if :5 (ok) | try :4 finally :9 :10 if (!ok) return recover() > try :2 finally :12 :13 cleanup() :14 restore()"),"{first}");
        let direct = show(&code.replace("await work()", "work()"), 5, &["--json"])?;
        assert!(
            direct.contains("return handler :7 if :5 (ok) | try :4")
                && !direct.contains("return await"),
            "{direct}"
        );
        let other = show(code, 6, &[])?;
        assert!(
            other.contains("return handler :7 unless :5 (ok)"),
            "{other}"
        );
        let caught = show(code, 8, &[])?;
        assert!(
            caught.contains("throw catch :7 | try :4 finally :9"),
            "{caught}"
        );
        let replaced = show(code, 10, &[])?;
        assert!(
            replaced.contains("return if :10 (!ok) | try :2 finally :12")
                && !replaced.contains("finally :9"),
            "{replaced}"
        );
        let nested = show(code, 3, &[])?;
        assert!(!nested.lines().any(|l| l.starts_with("scope ")), "{nested}");
        let changed = code
            .replace("return (await work())", "throw work()")
            .replace("cleanup()", "if (ok) { cleanup() }");
        let thrown = show(&changed, 5, &[])?;
        assert!(
            thrown.contains("throw handler :7 if :5 (ok)")
                && thrown.contains(":13 if (ok) :13 cleanup()"),
            "{thrown}"
        );
        let dispatch = r#"export async function dispatch(one, handler, respond) {
    if (one) {
        try {
            const nested = () => { throw handler() }
            const result = await handler()
            return result
        } catch (error) {
            if (error instanceof Error) return respond(error)
            throw error
        }
    }
    return one === false
        ? handler().then(respond)
            .catch(error => respond(error))
        : handler()
}"#;
        let awaited = show(dispatch, 5, &["--exact"])?;
        assert!(
            awaited.contains(
                "statement await if :2 (one) handler :7 | :5 const result = await handler()"
            ) && awaited.contains(
                "catch (error) :8 if (error instanceof Error) return respond(error) :9 throw error"
            ),
            "{awaited}"
        );
        let rethrow = show(dispatch, 9, &["--json"])?;
        assert!(
            rethrow.contains("throw if :2 (one) catch :7 | :9 throw error")
                && !rethrow.contains("handler :7"),
            "{rethrow}"
        );
        let nested = show(dispatch, 4, &[])?;
        assert!(
            !nested.lines().any(|row| row.starts_with("scope ")),
            "{nested}"
        );
        let chained = show(dispatch, 14, &["--exact"])?;
        assert!(
            chained.contains("call if :12 one === false | :14 catch(error => respond(error))"),
            "{chained}"
        );
        let choice = show(dispatch, 12, &[])?;
        assert!(
            choice.contains("return | :12 one === false then :13 handler().then(respond) :14 .catch(error => respond(error)) else :15 handler()") && !choice.contains("if :2 (one)"),
            "{choice}"
        );
        let uncalled = dispatch.replace(".catch(error => respond(error))", ".catch");
        let no_choice = show(&uncalled, 12, &[])?;
        assert!(!no_choice.contains("scope "), "{no_choice}");
        let removed = show(&uncalled, 14, &["--json"])?;
        assert!(!removed.contains("\"t\":\"scope\""), "{removed}");
        let changed = dispatch
            .replace("await handler()", "handler()")
            .replace("return respond(error)", "throw error");
        let direct = show(&changed, 5, &[])?;
        assert!(
            direct.contains("statement if :2 (one) handler :7")
                && direct.contains(":8 if (error instanceof Error) throw error")
                && !direct.contains("statement await"),
            "{direct}"
        );
    }
    Ok(())
}

#[test]
fn cited_typescript_locals_keep_the_nearest_function() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("typescript-local")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let source = "export function first() {\n  const localRule = () => true\n  return localRule()\n}\nexport function second(localRule: () => boolean) {\n  return [1].map(() => {\n    const localRule = (function() { return false })\n    return localRule()\n  })\n}\nfunction factory() {\n  function inner() { return 1 }\n  return inner()\n}\nconst outer = () => true\nfunction scopes() {\n  { const item = () => 0 } { const item = () => 1 }\n}\n";
    fs::write(root.join("rule.ts"), source)?;
    let show = |line: u32, json: bool| -> std::io::Result<String> {
        let mut command = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0);
        command
            .args(["show", &format!("rule.ts:{line}"), "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"));
        if json {
            command.arg("--json");
        }
        let output = command.output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let first = show(2, false)?;
    assert!(first.starts_with("rule.ts:1-4 fn first\n"), "{first}");
    assert!(
        first.contains("local localRule rule.ts:2+34 in :1+7"),
        "{first}"
    );
    let nested = show(7, true)?;
    assert!(nested.contains(r#""t":"local","name":"localRule","path":"rule.ts","line":7,"byte":166,"owner_line":6,"owner_byte":148,"conf":"exact""#), "{nested}");
    assert_eq!(nested.matches(r#""t":"local""#).count(), 1);
    let named = show(12, false)?;
    assert!(
        named.contains("local inner rule.ts:12+270 in :11+238"),
        "{named}"
    );
    let siblings = show(17, false)?;
    assert!(
        siblings.contains("local item rule.ts:17+365 in :16+335\nlocal item :17+390 in :16+335"),
        "{siblings}"
    );
    for line in [3, 5, 8, 15] {
        let other = show(line, true)?;
        assert!(!other.contains(r#""t":"local""#), "{other}");
        assert!(!other.contains(r#""kind":"calls""#), "{other}");
    }
    Ok(())
}

#[test]
fn find_typescript_locals_checks_candidate_files_against_syntax() -> std::io::Result<()> {
    let fixture = Fixture(support::exclusive_dir("find-local")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    let source = "export function factory() {\n  const registerRule = (rule: string) => rule\n  return registerRule('a')\n}\n";
    fs::write(root.join("a.ts"), source)?;
    fs::write(root.join("b.test.ts"), source)?;
    fs::write(
        root.join("decoy.ts"),
        "const registerRule = () => true\nfunction unrelated() {\n // const registerRule = () => false\n const registerRuleExtra = () => false\n return 'const registerRule = () => false'\n}\n",
    )?;
    let find = |options: &[&str]| -> std::io::Result<String> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["find", "registerRule", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .args(options)
            .output()?;
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).map_err(std::io::Error::other)
    };
    let text = find(&[])?;
    assert!(
        text.starts_with(
            "local registerRule a.ts:2+36 in :1+7\nlocal registerRule b.test.ts:2+36 in :1+7\n"
        ),
        "{text}"
    );
    assert_eq!(text.matches("local registerRule ").count(), 2);
    let json = find(&["--json", "--no-tests"])?;
    assert_eq!(json.matches(r#""t":"local""#).count(), 1);
    assert!(
        json.contains(r#""name":"registerRule","path":"a.ts","line":2"#),
        "{json}"
    );
    let only_test = find(&["-p", "b.test.ts"])?;
    assert!(
        only_test.starts_with("local registerRule b.test.ts:2+36"),
        "{only_test}"
    );
    fs::write(
        root.join("a.ts"),
        source.replace("registerRule", "otherRule"),
    )?;
    let edited = find(&[])?;
    assert!(!edited.contains("local registerRule a.ts:"), "{edited}");
    assert!(edited.contains("local registerRule b.test.ts:"), "{edited}");
    Ok(())
}

#[test]
fn python_list_callbacks_keep_lexical_identity() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("python-list-callback")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.py"),
        "def _shadowed(): pass\ndef use_parameter(_shadowed):\n    dispatch([_shadowed])\ndef use_assignment():\n    _shadowed = 1\n    dispatch([_shadowed])\ndef use_nested():\n    def _passed(): pass\n    dispatch([_passed])\ndef assignment_after_use():\n    dispatch([_shadowed])\n    _shadowed = 2\ndef typed_parameter(_shadowed: int):\n    dispatch([_shadowed])\ndef default_parameter(_shadowed=1):\n    dispatch([_shadowed])\ndef tuple_assignment():\n    _shadowed, other = (1, 2)\n    dispatch([_shadowed])\ndef loop_binding():\n    for _shadowed in []:\n        dispatch([_shadowed])\ndef enclosing_binding():\n    _shadowed = 1\n    def inner():\n        dispatch([_shadowed])\ndef import_binding():\n    import os as _shadowed\n    dispatch([_shadowed])\ndef variadic_binding(*_shadowed):\n    dispatch([_shadowed])\ndef outer_scope():\n    _inner = 1\n    def inner_scope():\n        def _inner(): pass\n        dispatch([_inner])\ndef _decorator(): pass\n@mark([_decorator])\ndef decorated(): pass\ndef lambda_binding():\n    return lambda _shadowed: [_shadowed]\ndef comprehension_binding():\n    return [[_shadowed] for _shadowed in []]\ndef _lambda_outer(): pass\ndef valid_lambda():\n    f = lambda _lambda_outer=1: [_lambda_outer]\n    dispatch([_lambda_outer])\ndef _default_value(): pass\ndef outer_default():\n    return lambda _default_value=[_default_value]: _default_value\ndef _ordinary_default(): pass\ndef use_default(_ordinary_default=[_ordinary_default]): pass\n",
    )?;
    for (name, expected_line) in [
        ("_passed", Some(9)),
        ("_shadowed", None),
        ("_inner", Some(36)),
        ("_decorator", Some(38)),
        ("_lambda_outer", Some(47)),
        ("_default_value", Some(50)),
        ("_ordinary_default", Some(52)),
    ] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", name, "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        if name == "_decorator" {
            assert!(
                incoming.iter().all(|edge| !edge.contains("decorated")),
                "{text}"
            );
        }
        match expected_line {
            Some(line) => assert!(
                incoming
                    .iter()
                    .any(|edge| edge.contains("\"kind\":\"uses\"")
                        && edge.contains(&format!("\"line\":{line},"))),
                "{text}"
            ),
            None => assert!(incoming.is_empty(), "{text}"),
        }
    }
    Ok(())
}

#[test]
fn python_global_list_callback_does_not_bind_to_an_enclosing_function() -> Result<(), Box<dyn Error>>
{
    let fixture = Fixture(support::exclusive_dir("python-list-global")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.py"),
        "def target(): pass\ndef outer():\n    def target(): pass\n    def inner():\n        global target\n        dispatch([target])\n    def other():\n        nonlocal target\n        dispatch([target])\ndef change():\n    global target\n    target = 1\n    dispatch([target])\ndef replaced(): pass\nreplaced = 1\ndef use_replaced():\n    global replaced\n    dispatch([replaced])\n",
    )?;
    for (location, expected) in [("callbacks.py:1", true), ("callbacks.py:3", false)] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", location, "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        let has_use = text.lines().any(|line| {
            line.contains("\"rel\":\"in\"")
                && line.contains("\"kind\":\"uses\"")
                && line.contains("\"line\":6,")
        });
        assert_eq!(has_use, expected, "{text}");
        let nonlocal_use = text.lines().any(|line| {
            line.contains("\"rel\":\"in\"")
                && line.contains("\"kind\":\"uses\"")
                && line.contains("\"line\":9,")
        });
        assert_eq!(nonlocal_use, !expected, "{text}");
        assert!(
            text.lines().all(|line| !line.contains("\"line\":13,")),
            "{text}"
        );
    }
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "callbacks.py:14", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines().all(|line| !line.contains("\"rel\":\"in\"")),
        "{text}"
    );
    Ok(())
}

#[test]
fn module_callback_values_are_used_without_calling_or_unshadowing_them()
-> Result<(), Box<dyn Error>> {
    for (extension, source, site) in [
        (
            "js",
            "function _passed() { return 1; }\nfunction _shadowed() { return 2; }\nfunction _unused() { return 3; }\nfunction other(_shadowed) { register(_shadowed); }\nregister(_passed);\n",
            5,
        ),
        (
            "ts",
            "function _passed() { return 1; }\nfunction _shadowed() { return 2; }\nfunction _unused() { return 3; }\nfunction other(_shadowed) { register(_shadowed); }\nregister(_passed);\n",
            5,
        ),
        // Python parameters are not recorded as bindings (pytest injects fixtures through
        // them), so its case has no shadowing parameter.
        (
            "py",
            "def _passed(): return 1\ndef _shadowed(): return 2\ndef _unused(): return 3\nregister(_passed)\n",
            4,
        ),
    ] {
        let fixture = Fixture(support::exclusive_dir("callback-values")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        let path = format!("callbacks.{extension}");
        fs::write(root.join(&path), source)?;
        for name in ["_passed", "_shadowed", "_unused"] {
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
                .args(["show", name, "--json", "--exact", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(fixture.0.join("index"))
                .output()?;
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let text = String::from_utf8(output.stdout)?;
            let incoming: Vec<_> = text
                .lines()
                .filter(|line| line.contains("\"rel\":\"in\""))
                .collect();
            if name == "_passed" {
                assert_eq!(incoming.len(), 1, "{extension}: {text}");
                assert!(
                    incoming[0].contains("\"kind\":\"uses\"")
                        && incoming[0].contains(&format!("\"path\":\"{path}\""))
                        && incoming[0].contains(&format!("\"line\":{site},")),
                    "{text}"
                );
            } else {
                assert!(incoming.is_empty(), "{extension} {name}: {text}");
            }
        }
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["audit", "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        for (name, dead) in [("_passed", false), ("_shadowed", true), ("_unused", true)] {
            let found = text.lines().any(|line| {
                line.contains("\"rel\":\"dead\"")
                    && line.contains(&format!("\"name\":\"callbacks.{name}\""))
            });
            assert_eq!(found, dead, "{extension} {name}: {text}");
        }
    }
    Ok(())
}

#[test]
fn anonymous_callback_parameters_do_not_shadow_outer_middleware_uses() -> Result<(), Box<dyn Error>>
{
    for extension in [
        "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "ets", "JS",
    ] {
        let fixture = Fixture(support::exclusive_dir("anonymous-callback-scope")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(
            root.join(format!("callbacks.{extension}")),
            "function middleware() { return 1; }\nregister(function(middleware) { consume(middleware); });\nregister(middleware);\n",
        )?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", "middleware", "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{extension}: {text}");
        assert!(
            incoming[0].contains("\"kind\":\"uses\"") && incoming[0].contains("\"line\":3,"),
            "{extension}: {text}"
        );
    }
    Ok(())
}

#[test]
fn html_private_function_is_not_visible_in_another_script() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("html-script-isolation")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.html"),
        "<script>\nfunction visible() {}\n(function(hidden) {})(null);\nhidden();\n</script>\n<script>\n(function() { function hidden() {} })();\nvisible();\n</script>\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "hidden", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(
        !text.lines().any(|line| line.contains("\"rel\":\"in\"")),
        "{text}"
    );
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "visible", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines()
            .any(|line| line.contains("\"rel\":\"in\"") && line.contains("\"line\":8,")),
        "{text}"
    );
    Ok(())
}

#[test]
fn html_script_local_function_identity_survives_document_merge() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("html-callback-identity")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.html"),
        "<h1>Header</h1>\n<script>function first() {}</script>\n<script>\nfunction middleware() {}\nregister(function(middleware) {\n function middleware() {}\n function inside() { middleware(); }\n inside();\n});\n</script>\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "callbacks.html:6", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines().any(|line| line.contains("\"rel\":\"in\"")
            && line.contains("\"line\":7,")
            && line.contains("\"kind\":\"calls\"")),
        "{text}"
    );
    Ok(())
}

#[test]
fn catch_parameters_shadow_only_inside_their_block() -> Result<(), Box<dyn Error>> {
    for extension in ["js", "ts"] {
        for parameter in ["handler", "{handler}", "[handler]"] {
            let fixture = Fixture(support::exclusive_dir("catch-parameter-scope")?);
            let root = fixture.0.join("repo");
            fs::create_dir(&root)?;
            fs::write(
                root.join(format!("callbacks.{extension}")),
                format!(
                    "function handler() {{}}\nfunction before() {{ handler(); }}\nfunction guarded() {{ try {{ throw 1; }} catch ({parameter}) {{\n handler();\n function inner() {{ handler(); }}\n inner();\n}} }}\nfunction after() {{ handler(); }}\n"
                ),
            )?;
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
                .args(["show", "handler", "--json", "--exact", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(fixture.0.join("index"))
                .output()?;
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout)?;
            let incoming: Vec<_> = text
                .lines()
                .filter(|line| line.contains("\"rel\":\"in\""))
                .collect();
            assert_eq!(incoming.len(), 2, "{extension}: {text}");
            assert!(
                incoming.iter().any(|line| line.contains("\"line\":2,")),
                "{text}"
            );
            assert!(
                incoming.iter().any(|line| line.contains("\"line\":8,")),
                "{text}"
            );
        }
    }
    Ok(())
}

#[test]
fn nested_named_function_parameter_shadows_outer_declaration_in_html() -> Result<(), Box<dyn Error>>
{
    let fixture = Fixture(support::exclusive_dir("html-nested-parameter")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.html"),
        "<script>\n(function() {\nfunction timestamp() {}\nfunction createGeneratedString(timestamp) { consume(timestamp); }\nregister(timestamp);\n})();\n</script>\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "timestamp", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    let incoming: Vec<_> = text
        .lines()
        .filter(|line| line.contains("\"rel\":\"in\""))
        .collect();
    assert_eq!(incoming.len(), 1, "{text}");
    assert!(incoming[0].contains("\"line\":5,"), "{text}");
    Ok(())
}

#[test]
fn callback_bindings_do_not_leak_between_sibling_functions() -> Result<(), Box<dyn Error>> {
    for extension in ["js", "ts"] {
        let fixture = Fixture(support::exclusive_dir("sibling-callback-scope")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(
            root.join(format!("callbacks.{extension}")),
            "function middleware() {}\nregister(function(middleware) { function inside() { consume(middleware); } inside(); });\nregister(function() { function middleware() {} consume(middleware); });\nregister(middleware);\n",
        )?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args([
                "show",
                &format!("callbacks.{extension}:1"),
                "--json",
                "--exact",
                "-C",
            ])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{extension}: {text}");
        assert!(incoming[0].contains("\"line\":4,"), "{extension}: {text}");
    }
    Ok(())
}

#[test]
fn callback_inner_function_can_shadow_a_parameter() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("callback-inner-declaration")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.js"),
        "function middleware() {}\nregister(function(middleware) {\n function middleware() {}\n function inside() { middleware(); }\n function inside2() { new middleware(); }\n inside(); inside2();\n});\nregister(middleware);\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "callbacks.js:3", "--json", "--exact", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.lines().any(|line| line.contains("\"rel\":\"in\"")
            && line.contains("\"line\":4,")
            && line.contains("\"kind\":\"calls\"")),
        "{text}"
    );
    assert!(
        text.lines().any(|line| line.contains("\"rel\":\"in\"")
            && line.contains("\"line\":5,")
            && line.contains("\"kind\":\"calls\"")),
        "{text}"
    );
    Ok(())
}

#[test]
fn callback_parameter_shadows_outer_function_inside_nested_named_function()
-> Result<(), Box<dyn Error>> {
    for extension in ["js", "ts"] {
        let fixture = Fixture(support::exclusive_dir("nested-callback-scope")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(
            root.join(format!("callbacks.{extension}")),
            "function middleware() {}\nregister(function(middleware) { function inside() { consume(middleware); } inside(); });\nregister(middleware);\n",
        )?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", "middleware", "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{extension}: {text}");
        assert!(incoming[0].contains("\"line\":3,"), "{extension}: {text}");
    }
    Ok(())
}

#[test]
fn named_function_expression_does_not_reference_an_outer_function() -> Result<(), Box<dyn Error>> {
    for extension in ["js", "ts"] {
        let fixture = Fixture(support::exclusive_dir("named-callback-scope")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(
            root.join(format!("callbacks.{extension}")),
            "function middleware() {}\nregister(function middleware() { consume(middleware); });\nregister(middleware);\n",
        )?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", "middleware", "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{extension}: {text}");
        assert!(incoming[0].contains("\"line\":3,"), "{extension}: {text}");
    }
    Ok(())
}

#[test]
fn embedded_script_callbacks_keep_their_own_scope() -> Result<(), Box<dyn Error>> {
    for (extension, source) in [
        (
            "vue",
            "<script>\nfunction middleware() {}\nregister(function(middleware) { consume(middleware); });\nregister(middleware);\n</script>\n",
        ),
        (
            "svelte",
            "<script>\nfunction middleware() {}\nregister(function(middleware) { consume(middleware); });\nregister(middleware);\n</script>\n",
        ),
        (
            "astro",
            "---\nfunction middleware() {}\nregister(function(middleware) { consume(middleware); });\nregister(middleware);\n---\n",
        ),
        (
            "html",
            "<script>\nfunction middleware() {}\nregister(function(middleware) { consume(middleware); });\nregister(middleware);\n</script>\n",
        ),
    ] {
        let fixture = Fixture(support::exclusive_dir("embedded-callback-scope")?);
        let root = fixture.0.join("repo");
        fs::create_dir(&root)?;
        fs::write(root.join(format!("callbacks.{extension}")), source)?;
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", "middleware", "--json", "--exact", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{extension}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|line| line.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{extension}: {text}");
        assert!(incoming[0].contains("\"line\":4,"), "{extension}: {text}");
    }
    Ok(())
}

#[test]
fn loop_bindings_do_not_name_an_outer_function() -> Result<(), Box<dyn Error>> {
    for extension in ["js", "ts"] {
        for source in [
            "function middleware() {}\nregister(() => { for (const middleware of [1]) consume(middleware); });\nregister(middleware);\n",
            "function middleware() {}\nregister(() => { for (const k of [1]) { var middleware = k; } consume(middleware); });\nregister(middleware);\n",
        ] {
            let fixture = Fixture(support::exclusive_dir("callback-loop-scope")?);
            let root = fixture.0.join("repo");
            fs::create_dir(&root)?;
            fs::write(root.join(format!("callbacks.{extension}")), source)?;
            let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
                .args(["show", "middleware", "--json", "--exact", "-C"])
                .arg(&root)
                .arg("--index-dir")
                .arg(fixture.0.join("index"))
                .output()?;
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout)?;
            let incoming: Vec<_> = text
                .lines()
                .filter(|line| line.contains("\"rel\":\"in\""))
                .collect();
            assert_eq!(incoming.len(), 1, "{extension}: {text}");
            assert!(incoming[0].contains("\"line\":3,"), "{extension}: {text}");
        }
    }
    Ok(())
}

#[test]
fn values_without_recorded_local_bindings_do_not_name_same_file_functions()
-> Result<(), Box<dyn Error>> {
    // Lua extraction records no local bindings, so `f` at line 2 may be the local of line 1
    // rather than the function of line 3: no `uses` edge is claimed.
    let fixture = Fixture(support::exclusive_dir("unrecorded-binding-values")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("values.lua"),
        "local f = load(\"return 1\")\nregister(f)\nfunction f() return 2 end\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "f", "--json", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    assert!(
        !text
            .lines()
            .any(|line| line.contains("\"rel\":\"in\"") && line.contains("\"kind\":\"uses\"")),
        "{text}"
    );
    Ok(())
}

#[test]
fn pascal_callbacks_with_required_arguments_are_values() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("pascal-callback-values")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("callbacks.pas"),
        include_bytes!("fixtures/pascal-callback-values.pas"),
    )?;
    for (name, kind, site) in [("Handler", "uses", 12), ("Answer", "calls", 13)] {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", name, "--exact", "--json", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout)?;
        let incoming: Vec<_> = text
            .lines()
            .filter(|row| row.contains("\"rel\":\"in\""))
            .collect();
        assert_eq!(incoming.len(), 1, "{text}");
        assert!(
            incoming[0].contains(&format!("\"kind\":\"{kind}\""))
                && incoming[0].contains(&format!("\"line\":{site},")),
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn python_default_values_are_uses_of_the_enclosing_binding() -> Result<(), Box<dyn Error>> {
    let fixture = Fixture(support::exclusive_dir("python-default-values")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("defaults.py"),
        "def _target(): return 1\ndef plain(callback=_target): return callback\ndef typed(callback: object = _target): return callback\n",
    )?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args(["show", "_target", "--exact", "--json", "-C"])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout)?;
    for (name, line) in [("defaults.plain", 2), ("defaults.typed", 3)] {
        assert!(
            text.lines().any(|row| row.contains("\"rel\":\"in\"")
                && row.contains(&format!("\"name\":\"{name}\""))
                && row.contains(&format!("\"line\":{line},"))
                && row.contains("\"kind\":\"uses\"")),
            "{text}"
        );
    }
    Ok(())
}

#[test]
fn untyped_callback_param_never_infers_streaming_type_by_callee_name() -> Result<(), Box<dyn Error>>
{
    // Regression lock for the reverted name-based Hono rule: a callee merely
    // named `stream` (including a reassigned binding or member) must not type an
    // untyped callback parameter as StreamingApi when the callee expects OtherApi.
    // A future signature-based rule must keep these negatives green while
    // adding positives only from resolved callee signatures.
    let fixture = Fixture(support::exclusive_dir("hono-callback-infer")?);
    let root = fixture.0.join("repo");
    fs::create_dir(&root)?;
    fs::write(
        root.join("local.ts"),
        "export class StreamingApi { write(value: string) { return value; } }\n\
         export class OtherApi { write(value: string) { return value; } }\n\
         function stream(cb: (x: OtherApi) => string) { return cb(new OtherApi()); }\n\
         export function wrong() { return stream((x) => x.write('other')); }\n\
         export function correct() { return stream((x: OtherApi) => x.write('other')); }\n\
         const worker = { stream(cb: (x: OtherApi) => string) { return cb(new OtherApi()); } };\n\
         export function wrongMember() { return worker.stream((x) => x.write('other')); }\n\
         function streamFirst(cb: (x: StreamingApi) => string) { return cb(new StreamingApi()); }\n\
         function streamSecond(cb: (x: OtherApi) => string) { return cb(new OtherApi()); }\n\
         export function reassigned() {\n\
             let stream: typeof streamFirst | typeof streamSecond = streamFirst;\n\
             stream = streamSecond;\n\
             return stream((x) => x.write('other'));\n\
         }\n",
    )?;
    for name in ["local.wrong", "local.wrongMember", "local.reassigned"] {
        let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
            .args(["show", name, "--json", "--all", "--no-tests", "-C"])
            .arg(&root)
            .arg("--index-dir")
            .arg(fixture.0.join("index"))
            .output()?;
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8(out.stdout)?;
        assert!(
            !text.contains("StreamingApi.write"),
            "false streaming edge for {name}: {text}"
        );
    }
    let out = support::command(env!("CARGO_BIN_EXE_silphscope"), &fixture.0)
        .args([
            "show",
            "local.correct",
            "--json",
            "--all",
            "--no-tests",
            "-C",
        ])
        .arg(&root)
        .arg("--index-dir")
        .arg(fixture.0.join("index"))
        .output()?;
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout)?;
    assert!(
        text.contains("OtherApi.write"),
        "typed control lost its edge: {text}"
    );
    Ok(())
}
