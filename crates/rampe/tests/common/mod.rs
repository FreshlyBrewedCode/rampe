//! A temporary computer with a store and a project to publish.

#![allow(dead_code)] // Each test file uses a part of it.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;

pub struct Machine {
    pub dir: tempfile::TempDir,
}

pub const APP: &str = r#"#!/bin/sh
echo "hello from $RAMPE_APP as ${RAMPE_VARIANT-plain}"
echo "$1" > "$RAMPE_RUN_DIR/argument"
case "$1" in
  fail) exit 3 ;;
  wait) while ! test -e "$2"; do sleep 0.05; done ;;
esac
"#;

impl Machine {
    pub fn new() -> Self {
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

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn git(&self, args: &[&str]) {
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

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_rampe"));
        command
            .args(args)
            .current_dir(self.path("project"))
            .env("RAMPE_STORE", self.path("store"))
            // Nothing may ever reach the real store, not even by mistake.
            .env("HOME", self.path("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME");
        command
    }

    /// Runs a command that must end with `code` and print JSON.
    #[track_caller]
    pub fn json(&self, code: i32, args: &[&str]) -> Value {
        let output = self.command(args).arg("--json").output().unwrap();
        check(code, args, &output);
        serde_json::from_slice(&output.stdout).unwrap()
    }

    #[track_caller]
    pub fn text(&self, code: i32, args: &[&str]) -> String {
        let output = self.command(args).output().unwrap();
        check(code, args, &output);
        String::from_utf8(output.stdout).unwrap()
    }

    /// Makes the next release differ from the last.
    pub fn change_app(&self, how: &str) {
        fs::write(self.path("project/app.sh"), format!("{APP}# {how}\n")).unwrap();
    }

    pub fn publish(&self) -> String {
        let release = self.json(0, &["publish"]);
        release["release"].as_str().unwrap().to_owned()
    }

    /// From now on releases carry their source.
    pub fn add_source(&self, section: &str) {
        let path = self.path("project/rampe.toml");
        let manifest = fs::read_to_string(&path).unwrap();
        fs::write(path, format!("{manifest}\n{section}\n")).unwrap();
    }

    /// Makes it look as if nobody had fetched or run anything here since yesterday.
    pub fn forget_use(&self) {
        let releases = |dir: PathBuf| fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        let yesterday = std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        for source in releases(self.path("store/releases")) {
            for release in releases(source).flat_map(releases) {
                if let Ok(lease) = fs::File::options().write(true).open(release.join("lease")) {
                    lease.set_modified(yesterday).unwrap();
                }
            }
        }
    }

    /// Replaces the manifest by one of format 2: `play` is started as `split` if nobody chooses,
    /// and the variant `long` is only for the hidden action `bench`.
    pub fn choose_variants(&self) {
        let target = target();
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
default_variant = "split"
[action.run.{target}]
command = ["bin/app", "play"]

[[action]]
id = "bench"
label = "Benchmark"
requires_variant = true
hidden = true
[action.run.{target}]
command = ["bin/app", "bench"]

[[variant]]
id = "split"
label = "Split"
actions = ["play"]
args = ["look=split"]

[[variant]]
id = "long"
label = "Long"
actions = ["bench"]
args = ["frames=600"]
"#
        );
        fs::write(self.path("project/rampe.toml"), manifest).unwrap();
        let script = "#!/bin/sh\necho \"${RAMPE_VARIANT-plain}: $*\"\nenv | grep -c ^RAMPE_\n";
        fs::write(self.path("project/app.sh"), script).unwrap();
    }

    pub fn record(&self, release: &str) -> PathBuf {
        let dir = self.path("store/releases/local/hello").join(release);
        dir.join("release.json")
    }

    /// Changes a record and signs it again with this machine's key, as another program could.
    pub fn sign_changed(&self, release: &str, change: impl FnOnce(&mut Value)) {
        use ed25519_dalek::Signer;
        let path = self.record(release);
        let mut record = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut record);
        let record = record.to_string();
        let key = fs::read_to_string(self.path("store/keys/publish.key")).unwrap();
        let (_, seed) = key.trim().rsplit_once(':').unwrap();
        let seed: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
        let key = ed25519_dalek::SigningKey::from_bytes(&seed);
        let signed = key.sign(format!("rampe release v1\0{record}").as_bytes());
        let id = self.json(0, &["key", "show"])["id"].clone();
        let signature = serde_json::json!({"key": id, "signature": hex::encode(signed.to_bytes())});
        fs::write(path.with_file_name("release.sig"), signature.to_string()).unwrap();
        fs::write(path, record).unwrap();
    }

    /// Starts `rampe run hello --action wait` and returns when the app is up.
    pub fn start_waiting(&self) -> (std::process::Child, String) {
        let args = ["run", "hello", "--action", "wait", "--json"];
        let null = std::process::Stdio::null;
        let child = self.command(&args).stdout(null()).spawn().unwrap();
        let mut run = String::new();
        until("the app writes its file", || {
            let runs = self.json(0, &["runs", "list"]);
            // An earlier run has such a file too.
            let first = runs["runs"].as_array().unwrap().first().cloned();
            let Some(first) = first.filter(|run| run["action"] == "wait") else {
                return false;
            };
            run = first["run"].as_str().unwrap().to_owned();
            Path::new(first["files_dir"].as_str().unwrap())
                .join("argument")
                .exists()
        });
        (child, run)
    }

    pub fn status(&self, run: &str) -> String {
        let run = self.json(0, &["runs", "show", run]);
        run["outcome"]["status"].as_str().unwrap().to_owned()
    }
}

#[track_caller]
pub fn check(code: i32, args: &[&str], output: &Output) {
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}\n{text}\n{errors}"
    );
}

#[track_caller]
pub fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn kill(signal: &str, process: &std::process::Child) {
    let id = process.id().to_string();
    let status = Command::new("kill").args([signal, &id]).status().unwrap();
    assert!(status.success());
}

pub fn target() -> String {
    let arch = std::env::consts::ARCH.replace("aarch64", "arm64");
    format!("{}-{arch}", std::env::consts::OS)
}
