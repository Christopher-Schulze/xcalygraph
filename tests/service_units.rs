//! What a server starts: units, drop-ins, timers and crontabs with the files they need. Paths belong
//! to the tree of the definition; nothing is looked up on the machine that runs the query.

use crate::support;

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn Error>>;

struct Host(PathBuf);

impl Host {
    fn new(files: &[(&str, &str)]) -> Result<Self, Box<dyn Error>> {
        let host = Host(support::exclusive_dir("service-units")?);
        for (path, text) in files {
            host.write(path, text)?;
        }
        Ok(host)
    }

    fn write(&self, path: &str, text: &str) -> TestResult {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap_or(&self.0))?;
        fs::write(file, text)?;
        Ok(())
    }

    fn query(&self, args: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = support::command(env!("CARGO_BIN_EXE_silphscope"), &self.0)
            .args(args)
            .arg("-C")
            .arg(&self.0)
            .output()?;
        if !output.status.success() {
            return Err(format!("{output:?}").into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn holds(text: &str, pieces: &[&str]) -> TestResult {
    match pieces.iter().find(|piece| !text.contains(**piece)) {
        Some(piece) => Err(format!("{piece:?} missing in {text}").into()),
        None => Ok(()),
    }
}

fn lacks(root: &Path, text: &str, pieces: &[&str]) -> TestResult {
    match pieces.iter().find(|piece| text.contains(**piece)) {
        Some(piece) => Err(format!("{piece:?} in {text} of {}", root.display()).into()),
        None => Ok(()),
    }
}

const UNITS: &str = "etc/systemd/system";

#[test]
fn a_timer_reaches_the_script_of_its_service() -> TestResult {
    let host = Host::new(&[
        (
            "etc/systemd/system/backup.timer",
            "[Timer]\nOnCalendar=daily\n",
        ),
        (
            "etc/systemd/system/backup.service",
            "[Unit]\nDescription=Nightly copy\n[Service]\nExecStart=-/opt/app/backup.sh --all\n",
        ),
        ("opt/app/backup.sh", "#!/bin/sh\n"),
        ("opt/app/other.sh", "#!/bin/sh\n"),
    ])?;
    holds(
        &host.query(&["show", "backup.service"])?,
        &[
            "service backup.service: Nightly copy",
            "< backup.timer etc/systemd/system/backup.timer:1 runs",
            "> opt/app/backup.sh:1 runs",
        ],
    )?;
    holds(
        &host.query(&["path", "backup.timer", "opt/app/backup.sh"])?,
        &["backup.service", "opt/app/backup.sh"],
    )?;
    let impact = host.query(&["impact", "opt/app/backup.sh"])?;
    holds(&impact, &["< 1 backup.service", "< 2 backup.timer"])?;
    lacks(
        &host.0,
        &host.query(&["impact", "opt/app/other.sh"])?,
        &["backup"],
    )?;
    holds(
        &host.query(&["map"])?,
        &["backup.timer etc/systemd/system/backup.timer:1 > backup.service"],
    )?;
    // A timer can name another unit; the implied one is then out.
    host.write(
        "etc/systemd/system/backup.timer",
        "[Timer]\nOnCalendar=daily\nUnit=copy.service\n",
    )?;
    host.write(
        "etc/systemd/system/copy.service",
        "[Service]\nExecStart=/opt/app/other.sh\n",
    )?;
    holds(
        &host.query(&["show", "backup.timer"])?,
        &["> copy.service etc/systemd/system/copy.service:1 runs"],
    )?;
    lacks(
        &host.0,
        &host.query(&["show", "backup.service"])?,
        &["backup.timer"],
    )
}

#[test]
fn relative_paths_start_at_the_working_directory_of_their_own_unit() -> TestResult {
    let unit = |folder: &str| {
        format!(
            "[Service]\nWorkingDirectory=/opt/{folder}\nExecStart=/usr/bin/python3 server.py \\\n  --config=config/app.yml\n"
        )
    };
    let host = Host::new(&[
        ("opt/a/server.py", "print(1)\n"),
        ("opt/b/server.py", "print(2)\n"),
        ("opt/a/config/app.yml", "port: 1\n"),
        ("opt/b/config/app.yml", "port: 2\n"),
    ])?;
    host.write(&format!("{UNITS}/a.service"), &unit("a"))?;
    host.write(&format!("{UNITS}/b.service"), &unit("b"))?;
    let first = host.query(&["show", "a.service"])?;
    holds(
        &first,
        &[
            "> opt/a/server.py:1 runs",
            "> opt/a/config/app.yml:1 references",
        ],
    )?;
    lacks(&host.0, &first, &["opt/b"])?;
    // Only the edited unit follows the edit.
    host.write(&format!("{UNITS}/a.service"), &unit("b"))?;
    let moved = host.query(&["show", "a.service"])?;
    holds(&moved, &["> opt/b/server.py:1 runs"])?;
    lacks(&host.0, &moved, &["opt/a"])?;
    holds(
        &host.query(&["show", "b.service"])?,
        &["> opt/b/server.py:1 runs"],
    )?;
    // Without a working directory the start folder is unknown, and nothing is guessed.
    host.write(
        &format!("{UNITS}/a.service"),
        "[Service]\nExecStart=/usr/bin/python3 server.py\n",
    )?;
    lacks(
        &host.0,
        &host.query(&["show", "a.service"])?,
        &["runs", "missing"],
    )
}

#[test]
fn a_required_file_is_missing_and_an_optional_one_is_not() -> TestResult {
    let host = Host::new(&[(
        "etc/systemd/system/app.service",
        "[Service]\nEnvironmentFile=-/etc/default/local\nEnvironmentFile=/etc/default/app\nExecStart=/srv/run.sh --out /srv/result.txt\nExecReload=/bin/kill -HUP $MAINPID\nExecStop=/srv/%i.sh\n",
    )])?;
    // Without the folder the tree is a part of a host and proves nothing about it.
    lacks(
        &host.0,
        &host.query(&["show", "app.service"])?,
        &["missing"],
    )?;
    host.write("etc/default/other", "A=1\n")?;
    host.write("srv/other.sh", "#!/bin/sh\n")?;
    let card = host.query(&["show", "app.service"])?;
    holds(
        &card,
        &[
            "! missing /etc/default/app etc/systemd/system/app.service:3",
            "! missing /srv/run.sh :4",
        ],
    )?;
    lacks(
        &host.0,
        &card,
        &["default/local", "result.txt", "kill", "%i"],
    )?;
    let audit = host.query(&["audit"])?;
    holds(&audit, &["/srv/run.sh etc/systemd/system/app.service:4"])?;
    host.write("srv/run.sh", "#!/bin/sh\n")?;
    host.write("etc/default/app", "PORT=1\n")?;
    let card = host.query(&["show", "app.service"])?;
    holds(
        &card,
        &["> srv/run.sh:1 runs", "> etc/default/app:1 references"],
    )?;
    lacks(&host.0, &card, &["missing"])?;
    // `/bin/sh` exists on this machine but not in the tree: the answer speaks about the tree.
    host.write(
        "etc/cron.d/job",
        "0 3 * * * root /opt/../bin/../usr/local/none.sh\n5 * * * * root /etc/hosts.sh\n",
    )?;
    holds(
        &host.query(&["audit"])?,
        &["/etc/hosts.sh etc/cron.d/job:2"],
    )
}

#[test]
fn a_drop_in_names_what_it_replaces_in_the_unit_beside_it() -> TestResult {
    let host = Host::new(&[
        (
            "etc/systemd/system/app.service",
            "[Service]\nExecStart=/srv/old.sh\n",
        ),
        (
            "etc/systemd/system/app.service.d/10-new.conf",
            "[Service]\nExecStart=\nExecStart=/srv/new.sh\n",
        ),
        (
            "image/etc/systemd/system/app.service",
            "[Service]\nExecStart=/srv/old.sh\n",
        ),
        ("srv/old.sh", "#!/bin/sh\n"),
        ("srv/new.sh", "#!/bin/sh\n"),
        ("image/srv/old.sh", "#!/bin/sh\n"),
    ])?;
    holds(
        &host.query(&["show", "app.service.d/10-new.conf"])?,
        &[
            "drop-in of app.service, replaces ExecStart",
            "> srv/new.sh:1 runs",
            "> app.service etc/systemd/system/app.service:1",
        ],
    )?;
    let own = host.query(&["show", "etc/systemd/system/app.service:1"])?;
    holds(
        &own,
        &["< app.service.d/10-new.conf", "> srv/old.sh:1 runs"],
    )?;
    // The other tree has its own root, its own script and no drop-in.
    let other = host.query(&["show", "image/etc/systemd/system/app.service:1"])?;
    holds(&other, &["> image/srv/old.sh:1 runs"])?;
    lacks(&host.0, &other, &["10-new"])?;
    host.write(
        "etc/systemd/system/app.service.d/10-new.conf",
        "[Service]\nEnvironment=A=1\n",
    )?;
    let added = host.query(&["show", "app.service.d/10-new.conf"])?;
    holds(&added, &["drop-in of app.service\n"])?;
    lacks(&host.0, &added, &["replaces"])
}

#[test]
fn cron_jobs_start_in_the_folder_they_change_to() -> TestResult {
    let host = Host::new(&[
        (
            "etc/cron.d/app",
            "# m h dom mon dow user command\nMAILTO=ops\n0 3 * * * root /opt/app/clean.sh >/dev/null\n@daily app cd /opt/app && python3 health.py\n5 * * * * app python3 health.py\n",
        ),
        ("opt/app/health.py", "print(1)\n"),
        ("opt/app/clean.sh", "#!/bin/sh\n"),
        ("usr/lib/app/tick", "#!/bin/sh\n"),
        (
            "lib/systemd/system/tick.service",
            "[Service]\nExecStart=/usr/lib/app/tick now\nExecStop=/usr/lib/app/gone\n",
        ),
    ])?;
    let packaged = host.query(&["show", "tick.service"])?;
    holds(&packaged, &["> usr/lib/app/tick:1 runs"])?;
    lacks(&host.0, &packaged, &["missing"])?;
    let map = host.query(&["map"])?;
    holds(
        &map,
        &[
            "clean.sh etc/cron.d/app:3 > opt/app/clean.sh",
            "health.py etc/cron.d/app:4 > opt/app/health.py",
        ],
    )?;
    lacks(&host.0, &map, &["etc/cron.d/app:5 >"])?;
    holds(&host.query(&["show", "clean.sh"])?, &["cron 0 3 * * *"])
}

#[test]
fn a_unit_kept_for_deployment_infers_its_program_and_misses_nothing() -> TestResult {
    let host = Host::new(&[
        (
            "deploy/app.service",
            "[Service]\nExecStart=/opt/app/bin/serve.sh\nExecStartPre=/opt/app/bin/built\nEnvironmentFile=/etc/default/app\n",
        ),
        ("bin/serve.sh", "#!/bin/sh\n"),
    ])?;
    let card = host.query(&["show", "app.service"])?;
    holds(&card, &["> bin/serve.sh:1 runs?"])?;
    lacks(&host.0, &card, &["missing"])?;
    lacks(
        &host.0,
        &host.query(&["audit"])?,
        &["/opt/app", "/etc/default"],
    )?;
    host.write("tools/bin/serve.sh", "#!/bin/sh\n")?;
    lacks(
        &host.0,
        &host.query(&["show", "app.service"])?,
        &["serve.sh:1 runs"],
    )
}
