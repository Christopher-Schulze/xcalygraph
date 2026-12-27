//! What a change left behind: callers with old arguments, readers of a removed field, clients of a
//! removed route, settings that one side lost, documents with the old name. Each case has the
//! repaired twin, which must be silent.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

type TestResult = Result<(), Box<dyn Error>>;

struct Project(PathBuf);

impl Project {
    fn new(files: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        let project = Project(support::exclusive_dir("partial-changes")?);
        for (path, text) in files {
            let file = project.0.join(path);
            fs::create_dir_all(file.parent().unwrap_or(&project.0))?;
            fs::write(file, text)?;
        }
        for args in [
            &["init", "-q"][..],
            &["add", "-A"],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-qm",
                "base",
            ],
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&project.0)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .status()?;
            if !status.success() {
                return Err(format!("git {args:?}: {status}").into());
            }
        }
        Ok(project)
    }

    fn edit(&self, path: &str, from: &str, to: &str) -> TestResult {
        let file = self.0.join(path);
        let text = fs::read_to_string(&file)?;
        if !text.contains(from) {
            return Err(format!("{from:?} is not in {path}").into());
        }
        fs::write(file, text.replace(from, to))?;
        Ok(())
    }

    fn impact(&self, flags: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &self.0)
            .args(["impact", "--diff", "-C"])
            .arg(&self.0)
            .args(flags)
            .output()?;
        if !output.status.success() {
            return Err(format!("{output:?}").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line<'a>(text: &'a str, start: &str) -> Result<&'a str, Box<dyn Error>> {
    text.lines()
        .find(|line| line.starts_with(start))
        .ok_or_else(|| format!("no line {start:?} in {text}").into())
}

const STORE: &str = "package app\n\nfunc Save(id int, email string) error { return nil }\n";
const JOBS: &str = "package app\n\nfunc first() { Save(1, \"a\") }\n\nfunc second() { Save(2, \"b\") }\n\nfunc spread() { Save(pair()) }\n\nfunc pair() (int, string) { return 1, \"\" }\n";

#[test]
fn a_go_caller_with_old_arguments_stands_first_until_it_is_repaired() -> TestResult {
    let project = Project::new(&[
        ("go.mod", "module app\n"),
        ("store.go", STORE),
        ("jobs.go", JOBS),
    ])?;
    project.edit("store.go", "email string)", "email string, force bool)")?;
    project.edit("jobs.go", "Save(1, \"a\")", "Save(1, \"a\", true)")?;
    let partial = project.impact(&[])?;
    let open = line(&partial, "< 1 second")?;
    assert!(
        open.contains("! :5 Save passes 2, takes (id, email, force)"),
        "{partial}"
    );
    // `Save(pair())` hands over as many values as `pair` returns.
    assert!(partial.matches("passes").count() == 1, "{partial}");
    let json = project.impact(&["--json"])?;
    assert!(
        json.contains("\"misfit\":\"Save passes 2, takes (id, email, force)\",\"misfit_line\":5"),
        "{json}"
    );
    project.edit("jobs.go", "Save(2, \"b\")", "Save(2, \"b\", false)")?;
    let complete = project.impact(&[])?;
    assert!(!complete.contains("passes"), "{complete}");
    // An edited caller with the wrong number says so in its own line.
    project.edit(
        "jobs.go",
        "Save(2, \"b\", false)",
        "Save(2, \"b\", false, 1)",
    )?;
    let edited = project.impact(&[])?;
    assert!(
        line(&edited, "~ second")?.contains("! :5 Save passes 4, takes (id, email, force)"),
        "{edited}"
    );
    Ok(())
}

#[test]
fn python_names_and_defaults_decide_what_a_call_may_pass() -> TestResult {
    let project = Project::new(&[
        (
            "tool.py",
            "class Tool:\n    def convert(self, value, unit):\n        return value\n\n    @staticmethod\n    def plain(value):\n        return value\n",
        ),
        (
            "job.py",
            "from tool import Tool\n\n\ndef named():\n    return Tool().convert(2, unit=\"k\")\n\n\ndef bound(tool: Tool):\n    return tool.convert(1, \"m\")\n\n\ndef unbound():\n    return Tool.convert(Tool(), 1, \"m\")\n\n\ndef spread(tool: Tool, args):\n    return tool.convert(*args)\n",
        ),
    ])?;
    project.edit("tool.py", "value, unit)", "value, scale)")?;
    let renamed = project.impact(&[])?;
    assert!(
        line(&renamed, "< 1 named")?.contains("! :5 convert passes unit=, takes (value, scale)"),
        "{renamed}"
    );
    assert!(renamed.matches("passes").count() == 1, "{renamed}");
    // The old name with a default is a working adapter.
    project.edit("tool.py", "value, scale)", "value, scale=None, unit=None)")?;
    let adapter = project.impact(&[])?;
    assert!(!adapter.contains("passes"), "{adapter}");
    project.edit("tool.py", "scale=None, unit=None)", "unit, *, exact)")?;
    let keyword = project.impact(&[])?;
    assert!(
        line(&keyword, "< 1 bound")?.contains("! :9 convert passes 2, takes (value, unit, exact)"),
        "{keyword}"
    );
    assert!(
        !line(&keyword, "< 1 spread")?.contains("passes"),
        "{keyword}"
    );
    project.edit(
        "tool.py",
        "    def convert",
        "    @wrapped\n    def convert",
    )?;
    let decorated = project.impact(&[])?;
    assert!(!decorated.contains("passes"), "{decorated}");
    Ok(())
}

#[test]
fn typescript_optional_and_overloaded_parameters_accept_old_calls() -> TestResult {
    let project = Project::new(&[
        (
            "greet.ts",
            "export function greet(name: string): string {\n  return name;\n}\n",
        ),
        (
            "page.ts",
            "import { greet } from \"./greet\";\n\nexport function page() {\n  return greet(\"b\");\n}\n",
        ),
    ])?;
    project.edit("greet.ts", "name: string)", "name: string, lang: string)")?;
    let required = project.impact(&[])?;
    assert!(
        line(&required, "< 1 page")?.contains("! :4 greet passes 1, takes (name, lang)"),
        "{required}"
    );
    for fits in ["lang?: string", "lang = \"de\"", "...rest: string[]"] {
        let before = fs::read_to_string(project.0.join("greet.ts"))?;
        project.edit("greet.ts", "lang: string", fits)?;
        let text = project.impact(&[])?;
        assert!(!text.contains("passes"), "{fits}: {text}");
        fs::write(project.0.join("greet.ts"), before)?;
    }
    project.edit(
        "greet.ts",
        "export function greet",
        "export function greet(name: string): string;\nexport function greet",
    )?;
    let overloaded = project.impact(&[])?;
    assert!(!overloaded.contains("passes"), "{overloaded}");
    Ok(())
}

#[test]
fn readers_of_a_removed_field_are_dependents_of_the_removal() -> TestResult {
    let project = Project::new(&[
        ("go.mod", "module app\n"),
        (
            "user.go",
            "package app\n\ntype User struct {\n\tID    int\n\tEmail string\n}\n\ntype Other struct{ Email string }\n",
        ),
        (
            "read.go",
            "package app\n\nfunc mail(u User) string { return u.Email }\n\nfunc id(u User) int { return u.ID }\n\nfunc other(o Other) string { return o.Email }\n",
        ),
    ])?;
    project.edit("user.go", "\tEmail string", "\tMail string")?;
    let partial = project.impact(&[])?;
    assert!(
        partial.contains("~ User.Email user.go:3 removed"),
        "{partial}"
    );
    assert!(
        line(&partial, "< 1 mail")?.contains("! :3 uses removed User.Email"),
        "{partial}"
    );
    assert!(
        !partial.contains("< 1 other") && partial.matches("User.Email").count() == 2,
        "{partial}"
    );
    project.edit("read.go", "u.Email", "u.Mail")?;
    let complete = project.impact(&[])?;
    assert!(complete.matches("User.Email").count() == 1, "{complete}");
    Ok(())
}

#[test]
fn a_client_of_a_removed_route_and_a_lost_setting_are_named() -> TestResult {
    let project = Project::new(&[
        ("go.mod", "module app\n"),
        (
            "routes.go",
            "package app\n\nimport (\n\t\"net/http\"\n\t\"os\"\n)\n\nfunc Register(mux *http.ServeMux) {\n\tmux.HandleFunc(\"GET /users/{id}\", show)\n}\n\nfunc show(w http.ResponseWriter, r *http.Request) { println(os.Getenv(\"APP_MAIL\")) }\n",
        ),
        (
            "client.ts",
            "export async function load(id: number) {\n  return fetch(`/users/${id}`);\n}\n\nexport async function teams() {\n  return fetch(`/teams/1`);\n}\n",
        ),
        (".env.example", "APP_MAIL=a\nAPP_OLD=b\n"),
        ("use.md", "# Use\n\nThe handler `show` answers.\n"),
    ])?;
    project.edit("routes.go", "/users/{id}", "/members/{id}")?;
    project.edit("routes.go", "APP_MAIL", "APP_SENDER")?;
    project.edit("routes.go", "show", "present")?;
    let partial = project.impact(&[])?;
    assert!(
        line(&partial, "< 1 load client.ts:1?")?.contains(">2 /users/*"),
        "{partial}"
    );
    assert!(!partial.contains("teams"), "{partial}");
    for expected in [
        "! read APP_SENDER routes.go:12 undefined",
        "! defined APP_MAIL .env.example:1 unread",
        "! still named: use.md:3(show)",
    ] {
        assert!(partial.contains(expected), "{expected}: {partial}");
    }
    // Findings that the diff did not cause stay with `audit`.
    assert!(!partial.contains("APP_OLD"), "{partial}");
    project.edit("client.ts", "/users/", "/members/")?;
    project.edit(".env.example", "APP_MAIL", "APP_SENDER")?;
    project.edit("use.md", "show", "present")?;
    let complete = project.impact(&[])?;
    assert!(
        !complete.contains("/users/*") && !complete.contains("! "),
        "{complete}"
    );
    Ok(())
}

#[test]
fn go_parameters_and_literals_type_the_reader_of_a_shared_field_name() -> TestResult {
    let project = Project::new(&[
        ("go.mod", "module app\n"),
        (
            "types.go",
            "package app\n\ntype User struct{ Email string }\n\ntype Other struct{ Email string }\n",
        ),
        (
            "read.go",
            "package app\n\nfunc value(u User) string { return u.Email }\n\nfunc pointer(u *User) string { return u.Email }\n\nfunc made() string {\n\tu := &User{}\n\treturn u.Email\n}\n\nfunc spec() string {\n\tvar u Other\n\treturn u.Email\n}\n\nfunc hidden(u any) string { return u.(Other).Email }\n",
        ),
    ])?;
    let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &project.0)
        .args(["show", "User.Email", "-C"])
        .arg(&project.0)
        .output()?;
    let text = String::from_utf8(output.stdout)?;
    for reader in ["r value read.go:3", "r pointer :5", "r made :9"] {
        assert!(text.contains(reader), "{reader}: {text}");
    }
    assert!(!text.contains("spec"), "{text}");
    Ok(())
}

#[test]
fn a_field_that_lives_on_in_another_form_is_not_removed() -> TestResult {
    let base = "class Option:\n    flag: bool\n\n    def __init__(self, flag):\n        self.name = \"\"\n\n\ndef read(option: Option):\n    return option.flag\n";
    let project = Project::new(&[("option.py", base)])?;
    for kept in [
        base.replace("    flag: bool\n\n", "").replace(
            "self.name = \"\"",
            "self.name = \"\"
        self.flag = flag",
        ),
        base.replace(
            "    flag: bool\n",
            "    @property\n    def flag(self):\n        return True\n",
        ),
    ] {
        fs::write(project.0.join("option.py"), &kept)?;
        let text = project.impact(&[])?;
        assert!(!text.contains("removed"), "{kept}: {text}");
    }
    fs::write(
        project.0.join("option.py"),
        base.replace("    flag: bool\n\n", ""),
    )?;
    let text = project.impact(&[])?;
    assert!(
        text.contains("~ Option.flag option.py:1 removed")
            && text.contains("uses removed Option.flag"),
        "{text}"
    );
    Ok(())
}

#[test]
fn a_change_that_drops_the_only_release_shows_the_open_exits() -> TestResult {
    let send = "async def send(client, hook):\n    response = await client.open()\n    try:\n        await hook(response)\n        return response\n    except BaseException:\n        await response.aclose()\n        raise\n";
    let project = Project::new(&[
        ("app.py", send),
        ("go.mod", "module app\n"),
        (
            "app.go",
            "package app\n\nimport \"os\"\n\nfunc read(p string) error {\n\tf, err := os.Open(p)\n\tif err != nil {\n\t\treturn err\n\t}\n\tdefer f.Close()\n\treturn use(f)\n}\n\nfunc old(p string) error {\n\tf, err := os.Open(p)\n\tif err != nil {\n\t\treturn err\n\t}\n\tif p == \"\" {\n\t\treturn nil\n\t}\n\treturn f.Close()\n}\n",
        ),
    ])?;
    // The function names no release any more, the earlier one did.
    project.edit("app.py", "        await response.aclose()\n", "")?;
    project.edit(
        "app.go",
        "\tdefer f.Close()\n\treturn use(f)",
        "\tprintln(p)\n\treturn nil",
    )?;
    let text = project.impact(&[])?;
    assert!(
        line(&text, "release f app.go:6+")?.contains("| open :11"),
        "{text}"
    );
    assert!(
        line(&text, "release response app.py:2+")?.contains("| open :7"),
        "{text}"
    );
    // An exit that was open before is no news of this change.
    project.edit("app.go", "if p == \"\"", "if p == \"-\"")?;
    let text = project.impact(&[])?;
    assert!(text.matches("release f").count() == 1, "{text}");
    // A hand-over, a context manager and the restored release keep the contract.
    project.edit(
        "app.go",
        "\tprintln(p)\n\treturn nil",
        "\tkeep(f)\n\treturn nil",
    )?;
    fs::write(
        project.0.join("app.py"),
        send.replace("await hook(response)", "await hook(response, 1)"),
    )?;
    let text = project.impact(&[])?;
    assert!(!text.contains("release "), "{text}");
    Ok(())
}
