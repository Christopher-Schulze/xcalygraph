//! Every spelling of a name that an agent copies from code, links or tools answers in the first call;
//! a real miss names what is near.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Output;

type TestResult = Result<(), Box<dyn Error>>;

struct Project(PathBuf);

impl Project {
    fn new() -> Result<Self, Box<dyn Error>> {
        let project = Project(support::exclusive_dir("name-forms")?);
        for (path, text) in [
            (
                "app/client.py",
                "import os\n\n\nclass Client:\n    def send(self):\n        return os.getenv(\"APP_HOST\", \"x\")\n\n    def close(self):\n        self.open = False\n",
            ),
            (
                "app/other.py",
                "class Other:\n    def send(self):\n        return 1\n",
            ),
            ("lib/util.py", "def helper():\n    return 1\n"),
            ("app/util.py", "def helper():\n    return 2\n"),
            (".env.example", "APP_HOST=secret-value\n"),
        ] {
            let file = project.0.join(path);
            fs::create_dir_all(file.parent().unwrap_or(&project.0))?;
            fs::write(file, text)?;
        }
        Ok(project)
    }

    fn run(&self, args: &[&str]) -> Result<Output, Box<dyn Error>> {
        Ok(support::command(env!("CARGO_BIN_EXE_silphscope"), &self.0)
            .args(args)
            .arg("-C")
            .arg(&self.0)
            .output()?)
    }

    fn text(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = self.run(args)?;
        if !output.status.success() {
            return Err(format!("{args:?}: {output:?}").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn copied_spellings_reach_the_same_card() -> TestResult {
    let project = Project::new()?;
    let card = project.text(&["show", "Client.send"])?;
    assert!(
        card.starts_with("app/client.py:5-6 method Client.send"),
        "{card}"
    );
    let absolute = project.0.canonicalize()?.join("app/client.py:6");
    for name in [
        "Client.send()",
        "Client.send(self)",
        "client.send",
        "app/client.py#L6",
        "client.py#L6-L7",
        "client.py:6",
        "client.py::Client.send",
        absolute.to_str().unwrap_or_default(),
    ] {
        assert_eq!(project.text(&["show", name])?, card, "{name}");
    }
    // Two files end like this: both are named, none is chosen.
    let output = project.run(&["show", "util.py"])?;
    assert_eq!(output.status.code(), Some(3));
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.contains("app/util.py") && text.contains("lib/util.py"),
        "{text}"
    );
    // A field of the exact name is no symbol in another case.
    let field = project.text(&["show", "Client.open"])?;
    assert!(field.contains("field Client.open"), "{field}");
    Ok(())
}

#[test]
fn a_miss_names_the_near_member_of_the_asked_owner() -> TestResult {
    let project = Project::new()?;
    let output = project.run(&["show", "Client.sned"])?;
    assert_eq!(output.status.code(), Some(4));
    let text = String::from_utf8(output.stderr)?;
    assert!(
        text.contains("near: Client.send app/client.py:5") && !text.contains("Other.send"),
        "{text}"
    );
    let text = String::from_utf8(project.run(&["show", "Client.banana"])?.stderr)?;
    assert!(!text.contains("near"), "{text}");
    let behind = project.text(&["show", "app/other.py:99"])?;
    assert!(behind.contains("! last line: app/other.py:3"), "{behind}");
    Ok(())
}

#[test]
fn several_names_share_one_answer() -> TestResult {
    let project = Project::new()?;
    let text = project.text(&["show", "Client.send", "Client.close", "nothing_here"])?;
    let place = |piece: &str| text.find(piece).ok_or_else(|| format!("{piece}: {text}"));
    assert!(place("method Client.send")? < place("method Client.close")?);
    assert!(place("method Client.close")? < place("! no symbol or file matches 'nothing_here'")?);
    let small = project.text(&["show", "Client.send", "Client.close", "-b", "100"])?;
    assert!(small.len() <= 300, "{small}");
    let output = project.run(&["show", "nothing_a", "nothing_b"])?;
    assert_eq!(output.status.code(), Some(4));
    Ok(())
}

#[test]
fn a_setting_shows_its_definitions_and_reads_without_the_value() -> TestResult {
    let project = Project::new()?;
    let text = project.text(&["show", "APP_HOST"])?;
    assert!(
        text.contains("w APP_HOST .env.example:1\n")
            && text.contains("e APP_HOST app/client.py:6 return os.getenv(\"APP_HOST\", \"x\")"),
        "{text}"
    );
    assert!(!text.contains("secret-value"), "{text}");
    let json = project.text(&["show", "APP_HOST", "--json"])?;
    assert!(
        json.contains("\"rel\":\"env_write\"") && !json.contains("secret-value"),
        "{json}"
    );
    Ok(())
}

#[test]
fn site_rows_name_only_the_other_end() -> TestResult {
    let project = Project::new()?;
    fs::write(
        project.0.join("app/use.py"),
        "from app.client import Client\n\n\ndef run(client: Client):\n    client.send()\n    return client.send()\n",
    )?;
    let text = project.text(&["show", "Client.send", "--all"])?;
    for row in ["@ run app/use.py:5+68 calls\n", "@ run :6+93 calls\n"] {
        assert!(text.contains(row), "{row}: {text}");
    }
    let text = project.text(&["show", "run", "--all"])?;
    assert!(
        text.contains("@ :5+68 calls Client.send app/client.py:5"),
        "{text}"
    );
    Ok(())
}
