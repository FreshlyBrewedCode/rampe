//! The real `rampe` command from `key create` to `storage clean`, with a shell script as the app.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;

struct Machine {
    dir: tempfile::TempDir,
}

const APP: &str = r#"#!/bin/sh
echo "hello from $RAMPE_APP as ${RAMPE_VARIANT-plain}"
echo "$1" > "$RAMPE_RUN_DIR/argument"
case "$1" in
  fail) exit 3 ;;
  wait) while ! test -e "$2"; do sleep 0.05; done ;;
esac
"#;

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let machine = Machine { dir };
        let target = target();
        let project = machine.path("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("app.sh"), APP).unwrap();
        fs::write(project.join(".gitignore"), "out/\n").unwrap();
        fs::write(
            project.join("build.sh"),
            "echo building; mkdir -p out/bin; cp app.sh out/bin/app; chmod +x out/bin/app",
        )
        .unwrap();
        let gate = machine.path("gate");
        let gate = gate.display();
        let manifest = format!(
            r#"
[app]
id = "hello"
name = "Hello"

[build.{target}]
command = ["sh", "build.sh"]
output = "out"

[[action]]
id = "play"
label = "Play"
[action.run.{target}]
command = ["bin/app", "play"]

[[action]]
id = "fail"
label = "Fail"
[action.run.{target}]
command = ["bin/app", "fail"]

[[action]]
id = "wait"
label = "Wait"
[action.run.{target}]
command = ["bin/app", "wait", "{gate}"]

[[variant]]
id = "loud"
label = "Loud"
"#
        );
        fs::write(project.join("rampe.toml"), manifest).unwrap();
        machine.git(&["init", "--quiet"]);
        machine.git(&["add", "."]);
        machine.git(&["commit", "--quiet", "-m", "Say hello"]);
        machine
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn git(&self, args: &[&str]) {
        let identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
        let status = Command::new("git")
            .args(identity)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(self.path("project"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .status()
            .unwrap();
        assert!(status.success());
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rampe"));
        command
            .args(args)
            .current_dir(self.path("project"))
            .env("RAMPE_STORE", self.path("store"))
            // Nothing may ever reach the real store, not even by mistake.
            .env("HOME", self.path("home"))
            .env_remove("XDG_DATA_HOME");
        command
    }

    /// Runs a command that must end with `code` and print JSON.
    #[track_caller]
    fn json(&self, code: i32, args: &[&str]) -> Value {
        let output = self.command(args).arg("--json").output().unwrap();
        check(code, args, &output);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[track_caller]
    fn text(&self, code: i32, args: &[&str]) -> String {
        let output = self.command(args).output().unwrap();
        check(code, args, &output);
        String::from_utf8(output.stdout).unwrap()
    }

    fn publish(&self) -> String {
        let release = self.json(0, &["publish"]);
        release["release"].as_str().unwrap().to_owned()
    }

    /// Starts `rampe run hello --action wait` and returns when the app is up.
    fn start_waiting(&self) -> (std::process::Child, String) {
        let args = ["run", "hello", "--action", "wait", "--json"];
        let null = std::process::Stdio::null;
        let child = self.command(&args).stdout(null()).spawn().unwrap();
        let mut run = String::new();
        until("the app writes its file", || {
            let runs = self.json(0, &["runs", "list"]);
            let Some(first) = runs["runs"].as_array().unwrap().first().cloned() else {
                return false;
            };
            run = first["run"].as_str().unwrap().to_owned();
            Path::new(first["files_dir"].as_str().unwrap())
                .join("argument")
                .exists()
        });
        (child, run)
    }

    fn status(&self, run: &str) -> String {
        let run = self.json(0, &["runs", "show", run]);
        run["outcome"]["status"].as_str().unwrap().to_owned()
    }
}

#[track_caller]
fn check(code: i32, args: &[&str], output: &Output) {
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}\n{text}\n{errors}"
    );
}

#[track_caller]
fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn kill(signal: &str, process: &std::process::Child) {
    let id = process.id().to_string();
    let status = Command::new("kill").args([signal, &id]).status().unwrap();
    assert!(status.success());
}

fn target() -> String {
    let arch = std::env::consts::ARCH.replace("aarch64", "arm64");
    format!("{}-{arch}", std::env::consts::OS)
}

#[test]
fn from_a_key_to_a_clean_store() {
    let machine = Machine::new();
    let error = machine.json(3, &["publish"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("rampe key create"), "{message}");

    let key = machine.json(0, &["key", "create"]);
    assert_eq!(machine.json(0, &["key", "show"]), key);
    machine.json(2, &["key", "create"]);

    let plan = machine.json(0, &["publish", "--dry-run"]);
    assert_eq!(plan["builds"][0]["target"], target());
    assert!(!machine.path("project/out").exists());

    let args = ["publish", "--notes", "Listen closely", "--version", "one"];
    let release = machine.json(0, &args);
    assert_eq!(release["title"], "Say hello");
    assert_eq!(release["version"], "one");
    assert_eq!(release["commit"]["dirty"], false);
    assert_eq!(release["state"], "ready");
    assert_eq!(release["key"], key["id"]);
    let id = release["release"].as_str().unwrap();

    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"][0], release);
    assert_eq!(machine.json(0, &["releases", "show", id]), release);
    assert_eq!(machine.json(0, &["releases", "show", &id[..18]]), release);
    assert_eq!(
        machine.json(0, &["releases", "verify"])["releases"][0]["ok"],
        true
    );

    let args = ["run", "hello", "--variant", "loud", "--note", "nice"];
    let run = machine.json(0, &args);
    assert_eq!(run["outcome"]["status"], "exited");
    assert_eq!(run["files"][0]["path"], "argument");
    let log = fs::read_to_string(run["log"].as_str().unwrap()).unwrap();
    assert_eq!(log, "hello from hello as loud\n");
    let run_id = run["run"].as_str().unwrap();
    assert_eq!(machine.json(0, &["runs", "show", run_id]), run);
    let shown = machine.text(0, &["runs", "show", run_id]);
    assert!(shown.contains("hello from hello as loud"), "{shown}");

    let failed = machine.json(7, &["run", "hello", id, "--action", "fail"]);
    assert_eq!(failed["outcome"]["code"], 3);
    machine.json(3, &["run", "nothing"]);
    machine.json(3, &["run", "hello", "--action", "fly"]);

    let policy = "keep_newest = 0\nkeep_days = 0\n";
    fs::write(machine.path("store/policy.toml"), policy).unwrap();
    machine.text(0, &["releases", "pin", id]);
    let clean = machine.json(0, &["storage", "clean", "--dry-run"]);
    assert_eq!(clean["releases"][0]["reason"], "pinned");
    machine.json(8, &["releases", "remove", id]);
    machine.text(0, &["releases", "unpin", id]);
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "old");
    assert_eq!(
        machine.json(5, &["run", "hello"])["error"]["kind"],
        "unavailable"
    );
    assert_eq!(
        machine.json(0, &["storage", "show"])["payloads"].as_u64(),
        Some(0)
    );
    assert_eq!(machine.json(0, &["runs", "list"])["runs"][1], run);
    machine.text(0, &["releases", "remove", id]);
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"].as_array().unwrap().len(), 0);
    assert!(!machine.path("home").exists());
}

#[test]
fn a_dirty_tree_is_recorded() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    fs::write(machine.path("project/new.txt"), "").unwrap();
    let output = machine.command(&["publish", "--json"]).output().unwrap();
    check(0, &["publish"], &output);
    let release: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(release["commit"]["dirty"], true);
    assert!(release["version"].as_str().unwrap().ends_with("+changes"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("warning: the working tree"));
}

#[test]
fn failed_builds_and_missing_programs_publish_nothing() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let script = machine.path("project/build.sh");
    fs::write(&script, "exit 9").unwrap();
    assert_eq!(
        machine.json(6, &["publish"])["error"]["kind"],
        "build-failed"
    );
    fs::write(&script, "mkdir -p out/bin; cp app.sh out/bin/app").unwrap();
    let error = machine.json(2, &["publish"]);
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("not executable"), "{message}");
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["releases"].as_array().unwrap().len(), 0);
}

#[test]
fn a_changed_release_does_not_run() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let id = machine.publish();
    let dir = machine.path("store/releases/local/hello").join(&id);
    let path = dir.join("release.json");
    let record = fs::read_to_string(&path).unwrap();
    fs::write(&path, record.replace("bin/app", "bin/bad")).unwrap();
    assert_eq!(
        machine.json(4, &["run", "hello", &id])["error"]["kind"],
        "refused"
    );
    machine.json(3, &["run", "hello"]);
    let verified = machine.json(4, &["releases", "verify"]);
    assert_eq!(verified["releases"][0]["ok"], false);
    let list = machine.json(0, &["releases", "list"]);
    assert_eq!(list["refused"][0]["release"], id);
    let runs = machine.json(0, &["runs", "list"]);
    assert_eq!(runs["runs"].as_array().unwrap().len(), 0);
}

#[test]
fn an_interrupt_ends_the_app_and_is_recorded() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    machine.publish();
    let (mut rampe, run) = machine.start_waiting();
    kill("-INT", &rampe);
    assert_eq!(rampe.wait().unwrap().code(), Some(7));
    assert_eq!(machine.status(&run), "killed");
}

#[test]
fn a_killed_launcher_leaves_a_running_app_and_then_a_lost_run() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    let id = machine.publish();
    let policy = "keep_newest = 0\nkeep_days = 0\n";
    fs::write(machine.path("store/policy.toml"), policy).unwrap();
    let (mut rampe, run) = machine.start_waiting();
    rampe.kill().unwrap();
    rampe.wait().unwrap();

    // The app itself lives on, so its files are safe.
    assert_eq!(machine.status(&run), "running");
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "in-use");
    machine.json(8, &["releases", "remove", &id]);

    fs::write(machine.path("gate"), "").unwrap();
    until("the run is lost", || machine.status(&run) == "lost");
    let clean = machine.json(0, &["storage", "clean"]);
    assert_eq!(clean["releases"][0]["reason"], "old");
    let settled = machine.json(0, &["runs", "show", &run]);
    assert_eq!(settled["outcome"]["status"], "lost");
    assert_eq!(settled["files"][0]["path"], "argument");
}

#[test]
fn a_publisher_killed_at_any_moment_leaves_a_sound_store() {
    let machine = Machine::new();
    machine.text(0, &["key", "create"]);
    // Large and incompressible enough that packing takes a moment.
    let noise: String = (0..60_000u64)
        .map(|n| format!("{:x}", n.wrapping_mul(0x9e37_79b9_7f4a_7c15)))
        .collect();
    fs::create_dir(machine.path("project/out")).unwrap();
    for file in 0..2 {
        let path = machine.path("project/out").join(format!("noise-{file}"));
        fs::write(path, format!("{file}{noise}")).unwrap();
    }
    let start = Instant::now();
    machine.publish();
    let whole = start.elapsed();
    for step in 0..20 {
        let mut publisher = machine
            .command(&["publish"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(whole * step / 18);
        let _ = publisher.kill();
        publisher.wait().unwrap();
    }

    let verified = machine.json(0, &["releases", "verify"]);
    let releases = verified["releases"].as_array().unwrap();
    assert!(!releases.is_empty() && releases.len() <= 21);
    for release in releases {
        assert_eq!(release["files"][0]["state"], "ok");
    }
    machine.json(0, &["storage", "clean"]);
    assert_eq!(machine.json(0, &["storage", "show"])["temporary"], 0);
    machine.publish();
}
