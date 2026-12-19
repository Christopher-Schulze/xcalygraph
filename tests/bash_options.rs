//! End-to-end Bash CLI option facts and trap handler references.

mod support;

use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Output;

type TestResult = Result<(), Box<dyn Error>>;

const BINARY: &str = env!("CARGO_BIN_EXE_silphscope");

struct Fixture {
    directory: PathBuf,
    root: PathBuf,
    index: PathBuf,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        let directory = support::exclusive_dir("bash-options")?;
        let root = directory.join("root");
        fs::create_dir(&root)?;
        Ok(Self {
            index: directory.join("index"),
            directory,
            root,
        })
    }

    fn write(&self, relative: &str, content: &str) -> io::Result<()> {
        let path = self.root.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)
    }

    fn run(&self, arguments: &[&str]) -> io::Result<Output> {
        support::command(BINARY, &self.directory)
            .args(arguments)
            .arg("-C")
            .arg(&self.root)
            .arg("--index-dir")
            .arg(&self.index)
            .output()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

#[test]
fn bats_pipe_attributes_only_valid_stages_and_respects_shadowing() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "helpers.bash",
        "producer() { return 42; }\nconsumer() { cat; }\ndecoy() { :; }\n",
    )?;
    fixture.write("suite.bats", r#"load helpers
@test "valid" {
  run --keep-empty-lines --separate-stderr -42 -- bats_pipe --returned-status=-2 -- producer decoy \| \
    consumer
}
@test "direct" { bats_pipe -1 'consumer' "|" "producer"; }
@test "plain" { run -- producer 'decoy'; }
@test "rejected" {
  run --typo decoy
  run -256 decoy
  run -1x decoy
  run bats_pipe decoy | echo consumer
  run bats_pipe --unknown decoy \| consumer
  run bats_pipe --returned-status
  run bats_pipe -2 producer \| decoy
  run bats_pipe --returned-status -3 decoy \| consumer
  run bats_pipe \| decoy
  run bats_pipe decoy \|
  run bats_pipe decoy \| \| consumer
  run bats_pipe echo "x|x" decoy
  run bats_pipe "$command" decoy \| cat
  run bats_pipe echo \| cat # \| decoy
}
@test "ordinary" { run -255 consumer; }
@test "continued word" {
  run decoy\
_suffix
  run bats_pipe echo \| decoy\
_suffix
}
"#)?;
    fixture.write(
        "clipped.bats",
        &format!(
            "load helpers\n@test 'clipped' {{ run bats_pipe decoy \\| producer {} \\|; }}\n",
            "x".repeat(4200)
        ),
    )?;
    fixture.write("local.bats", "load helpers\nrun() { echo \"$@\"; }\n@test 'private' { run bats_pipe decoy \\| producer; run decoy; }\n")?;
    fixture.write("override.bash", "bats_pipe() { echo \"$@\"; }\n")?;
    fixture.write(
        "loaded.bats",
        "load helpers\nload override\n@test 'overridden' { run bats_pipe decoy \\| consumer; }\n",
    )?;
    fixture.write(
        "script.sh",
        "source helpers.bash\nbats_pipe decoy \\| consumer\nrun decoy\n",
    )?;
    for (helper, expected) in [
        ("producer", &[3, 6, 7][..]),
        ("consumer", &[4, 6, 24][..]),
        ("decoy", &[][..]),
    ] {
        let output = fixture.run(&["show", helper, "--all", "--json", "-b", "4000"])?;
        assert!(output.status.success(), "{helper}");
        let shown = String::from_utf8(output.stdout)?;
        let edges: Vec<_> = shown
            .lines()
            .filter(|line| {
                line.contains("\"kind\":\"tests\"") || line.contains("\"kind\":\"calls\"")
            })
            .collect();
        assert_eq!(edges.len(), expected.len(), "{helper}: {shown}");
        for site in expected {
            let owner = match site {
                24 => "ordinary",
                6 => "direct",
                7 => "plain",
                _ => "valid",
            };
            assert!(
                edges.iter().any(|line| line
                    .contains(&format!("\"name\":\"suite.bats.@test {owner}\""))
                    && line.contains(&format!("\"line\":{site},"))
                    && line.contains("\"conf\":\"inferred\"")),
                "{helper}:{site} {shown}"
            );
        }
    }
    Ok(())
}

#[test]
fn literal_shell_commands_keep_sites_without_promoting_data() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write("helpers.sh", "target() { :; }\ndecoy() { :; }\n")?;
    fixture.write(
        "direct.sh",
        r#"source helpers.sh
single() { 'target'; }
double() { "target"; }
joined() { tar'ge't; }
escaped() { t\arget; }
nested() { echo "$(tar"get")"; }
stage() { cat | 'target'; }
invoke() { shift; "$1"; }
wrapper() { "invoke" decoy 'target'; }
literal() { eval 'echo decoy; target | cat'; }
split() { eval -- "echo decoy;" \
  'target'; }
multiline() { eval '
  "target"
  echo decoy'; }
stale() { local cmd="$1"; cmd=other; "$cmd"; }
noop() { echo 'data; "$@"'; }
data() {
  stale decoy
  noop decoy
  decoy"$suffix"
  decoy$var
  decoy$(echo hi)
  eval 'echo "decoy"'
  eval 'f() { decoy; }'
  eval 'decoy' "$tail"
  eval 'decoy; if'
  eval 'name=decoy'
  eval 'decoy"$var"'
  eval 'echo hi # decoy'
  eval 'eval decoy'
  local text=${var/<x:\$(decoy)>/}
  eval 'decoy' >out "$suffix"
  decoy$?
  decoy$@
  decoy`echo hi`
}
pattern() { local rp=${var/<x:$('target')>/}; }
redirected() { eval 'target' 3>&1 1>&4; }
"#,
    )?;
    fixture.write(
        "here.sh",
        r#"source helpers.sh
stream() {
  cat <<'END'
$(decoy)
eval 'decoy'
END
  cat <<END
$( "target" )
END
}
"#,
    )?;
    fixture.write("override.sh", "eval() { echo \"$@\"; }\n")?;
    fixture.write(
        "shadow.sh",
        "source helpers.sh\nsource override.sh\nshadow() { eval 'decoy'; }\n",
    )?;
    fixture.write(
        "large.sh",
        &format!(
            "source helpers.sh\nbig() {{ eval 'decoy; {}'; decoy{}; }}\n",
            " ".repeat(4100),
            "\\x".repeat(8192)
        ),
    )?;
    for (name, count) in [("decoy", 0), ("target", 13)] {
        let output = fixture.run(&["show", name, "--all", "--json", "-b", "4000"])?;
        let shown = String::from_utf8(output.stdout)?;
        assert!(output.status.success(), "{shown}");
        let calls: Vec<_> = shown
            .lines()
            .filter(|l| l.contains("\"kind\":\"calls\""))
            .collect();
        assert_eq!(calls.len(), count, "{shown}");
        if name == "target" {
            for (owner, line) in [
                ("single", 2),
                ("double", 3),
                ("joined", 4),
                ("escaped", 5),
                ("nested", 6),
                ("stage", 7),
                ("wrapper", 9),
                ("literal", 10),
                ("split", 12),
                ("multiline", 14),
                ("stream", 8),
                ("pattern", 38),
                ("redirected", 39),
            ] {
                let confidence = if matches!(line, 9 | 10 | 12 | 14 | 39) {
                    "inferred"
                } else {
                    "exact"
                };
                assert!(
                    calls
                        .iter()
                        .any(|call| call.contains(&format!(".{owner}\""))
                            && call.contains(&format!("\"line\":{line},"))
                            && call.contains(&format!("\"conf\":\"{confidence}\""))),
                    "{owner}: {shown}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn bats_forwarding_requires_a_live_helper_and_unshadowed_run() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "adapter.bash",
        r#"execute() { "$@"; }
forward() {
  local -a prefix=()
  prefix+=(execute)
  run "${prefix[@]}" "$@"
}
data() {
  local -a prefix=(echo)
  prefix+=(execute)
  run "${prefix[@]}" "$@"
}
subject() { :; }
"#,
    )?;
    fixture.write(
        "suite.bats",
        "load adapter\n@test 'forwarded' { forward subject; }\n@test 'printed' { data subject; }\n",
    )?;
    fixture.write(
        "shadow.bats",
        "load adapter\nrun() { echo \"$@\"; }\n@test 'shadowed' { forward subject; }\n",
    )?;
    let output = fixture.run(&["show", "subject", "--json", "--all"])?;
    let shown = String::from_utf8(output.stdout)?;
    assert!(output.status.success(), "{shown}");
    let callers: Vec<_> = shown
        .lines()
        .filter(|l| l.contains("\"kind\":\"tests\""))
        .collect();
    assert_eq!(callers.len(), 1, "{shown}");
    assert!(
        callers[0].contains("@test forwarded\"") && callers[0].contains("\"conf\":\"inferred\""),
        "{shown}"
    );
    Ok(())
}

#[test]
fn show_lists_static_getopts_options_and_trap_handlers_resolve() -> TestResult {
    let fixture = Fixture::new()?;
    fixture.write(
        "src/options.sh",
        include_str!("fixtures/languages/bash/scripts/options.sh"),
    )?;

    let output = fixture.run(&["show", "src/options.sh"])?;
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown = String::from_utf8(output.stdout)?;
    assert!(
        shown.starts_with("src/options.sh bash 46 lines 15 symbols\n"),
        "{shown}"
    );
    assert_eq!(shown.matches("arg=").count(), 9, "{shown}");
    for (name, signature) in [
        ("-a", "arg=none;case=16"),
        ("-b", "arg=required;case=17"),
        ("-c", "arg=none;case=18"),
        ("-d", "arg=none;case=*:21"),
        ("-z", "arg=none;case=none"),
        ("-x", "arg=none;case=*:36"),
        ("-y", "arg=none;case=*:36"),
        ("-m", "arg=none;case=ambiguous"),
        ("-n", "arg=none;case=ambiguous"),
    ] {
        let locator = format!("src/options.sh::{name}");
        let option = fixture.run(&["show", &locator])?;
        assert_eq!(option.status.code(), Some(0), "{locator}");
        let option = String::from_utf8(option.stdout)?;
        assert!(option.contains(" option "), "{locator}: {option}");
        assert!(option.contains(name), "{locator}: {option}");
        assert!(option.contains(signature), "{locator}: {option}");
    }
    assert!(
        !shown.contains("-q"),
        "dynamic optstring was promoted: {shown}"
    );

    let output = fixture.run(&["show", "cleanup"])?;
    assert_eq!(output.status.code(), Some(0));
    let shown = String::from_utf8(output.stdout)?;
    assert!(
        shown.lines().any(|item| item.contains("src/options.sh:8")),
        "trap caller at line 8 is missing: {shown}"
    );
    assert!(
        !shown.lines().any(|item| item.contains("src/options.sh:11")),
        "compound trap command text became a handler reference: {shown}"
    );

    let output = fixture.run(&["impact", "cleanup"])?;
    assert_eq!(output.status.code(), Some(0));
    let impact = String::from_utf8(output.stdout)?;
    assert!(
        impact.contains("src/options.sh"),
        "trap handler impact is missing its source file: {impact}"
    );

    let output = fixture.run(&["audit"])?;
    assert_eq!(output.status.code(), Some(0));
    let audited = String::from_utf8(output.stdout)?;
    assert!(
        !audited.contains("-a"),
        "options were treated as dead code: {audited}"
    );
    Ok(())
}
