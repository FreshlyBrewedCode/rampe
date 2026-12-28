//! Computers with temporary stores: one to look at, and another one that serves what it publishes
//! on loopback. Everything is made by `rampe-core` and `rampe-server`.

#![allow(dead_code)] // Each test file uses a part of it.

#[path = "../../../rampe-core/tests/common/alone.rs"]
mod alone;
#[path = "../../../rampe-server/tests/common/front.rs"]
pub mod front;
#[path = "../../../rampe-core/tests/common/github.rs"]
pub mod github;

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use ed25519_dalek::{Signer, SigningKey};
use rampe_core::ahead::{Care, Margin};
use rampe_core::github::tag;
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Target};
use rampe_core::publish;
use rampe_core::release::Release;
use rampe_core::repositories::LinkedRepository;
use rampe_core::server::Patience;
use rampe_core::store::{ReleaseRef, Store};
use rampe_server::{Access, Config, Server};
use rampe_ui::engine::{Engine, Event, Pace};
use rampe_ui::model::{Intent, Notice, Snapshot, State};
use rampe_ui::project::Leaving;
use serde_json::{Value, json};

pub fn id(text: &str) -> Id {
    text.parse().unwrap()
}

/// Publishes for this computer or for another kind.
pub struct Machine {
    pub dir: tempfile::TempDir,
    pub store: Store,
}

const APP: &str = r#"#!/bin/sh
echo "look: ${LOOK-none}"
case "$1" in
  wait) sleep 60 ;;
  fail) exit 3 ;;
esac
"#;

/// Part of a manifest: an action with `more` lines.
pub fn action(id: &str, label: &str, more: &str) -> String {
    format!(
        "[[action]]\nid = \"{id}\"\nlabel = \"{label}\"\n{more}\nrun.TARGET.command = [\"app\", \"{id}\"]\n"
    )
}

pub fn variant(id: &str, label: &str, more: &str) -> String {
    format!(
        "[[variant]]\nid = \"{id}\"\nlabel = \"{label}\"\n{more}\nenv = {{ LOOK = \"{id}\" }}\n"
    )
}

impl Machine {
    pub fn new() -> Self {
        alone::without_own_git_settings();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        store.create_key().unwrap();
        Machine { dir, store }
    }

    pub fn root(&self) -> PathBuf {
        self.store.root().to_owned()
    }

    pub fn publish(&self, title: &str) -> ReleaseRef {
        self.publish_for(title, Target::current().as_str())
    }

    pub fn publish_for(&self, title: &str, target: &str) -> ReleaseRef {
        ReleaseRef::from(&self.publish_with(title, target, title.as_bytes()))
    }

    pub fn publish_with(&self, title: &str, target: &str, data: &[u8]) -> Release {
        let parts = [
            action("play", "Play", ""),
            action("fail", "Fail", ""),
            action("wait", "Wait", ""),
            variant("garden", "Painted garden", ""),
            variant("flat", "Flat colours", ""),
        ];
        self.publish_parts(title, target, data, &parts.concat(), None)
    }

    /// With these actions and variants. `TARGET` in them is the platform.
    pub fn publish_parts(
        &self,
        title: &str,
        target: &str,
        data: &[u8],
        parts: &str,
        revision: Option<&str>,
    ) -> Release {
        let project = self.dir.path().join("project");
        let out = project.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("app"), APP).unwrap();
        fs::set_permissions(out.join("app"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(out.join("data"), data).unwrap();
        let manifest = format!(
            "[app]\nid = \"court\"\nname = \"Sunward Court\"\n[build.{target}]\noutput = \"out\"\n{}",
            parts.replace("TARGET", target)
        );
        fs::write(project.join("rampe.toml"), manifest).unwrap();
        let plan = publish::plan(publish::Request {
            manifest: project.join("rampe.toml"),
            title: Some(title.to_owned()),
            notes: "Look at the **fountain**.".to_owned(),
            revision: revision.map(str::to_owned),
            ..publish::Request::default()
        });
        publish::publish(&self.store, &plan.unwrap(), &mut |_| {}).unwrap()
    }

    /// One that carries its source too.
    pub fn publish_with_source(&self, title: &str, target: &str) -> ReleaseRef {
        self.publish_source_that_says(title, target, "")
    }

    /// The same with these lines in `[source]`.
    pub fn publish_source_that_says(&self, title: &str, target: &str, more: &str) -> ReleaseRef {
        self.publish_source_of(title, target, more, &[])
    }

    /// The same with these files in the source.
    pub fn publish_source_of(
        &self,
        title: &str,
        target: &str,
        more: &str,
        files: &[(&str, &[u8])],
    ) -> ReleaseRef {
        let project = self.dir.path().join("project");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join(".gitignore"), "out/\n").unwrap();
        fs::write(project.join("rampe.toml"), "").unwrap();
        fs::create_dir_all(project.join("tools")).unwrap();
        fs::write(project.join("tools/play"), "#!/bin/sh\n").unwrap();
        let executable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(project.join("tools/play"), executable).unwrap();
        for (name, data) in files {
            fs::write(project.join(name), data).unwrap();
        }
        for args in [&["init", "--quiet"] as &[&str], &["add", "."]] {
            let git = std::process::Command::new("git")
                .args(args)
                .current_dir(&project)
                .status();
            assert!(git.unwrap().success());
        }
        let parts = action("play", "Play", "") + "[source]\n" + more;
        let release = self.publish_parts(title, target, title.as_bytes(), &parts, None);
        ReleaseRef::from(&release)
    }

    /// Changes the record and signs it again with the right key, as another program could.
    pub fn sign_changed(&self, release: &ReleaseRef, change: impl FnOnce(&mut Value)) {
        let root = self.root();
        let releases = root.join("releases").join(release.source.as_str());
        let dir = releases
            .join(release.app.as_str())
            .join(release.release.as_str());
        let path = dir.join("release.json");
        let mut record = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        change(&mut record);
        let record = record.to_string();
        let key = fs::read_to_string(root.join("keys/publish.key")).unwrap();
        let (_, seed) = key.trim().rsplit_once(':').unwrap();
        let seed: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
        let key = SigningKey::from_bytes(&seed);
        let signed = key.sign(format!("rampe release v1\0{record}").as_bytes());
        let id = self.store.public_key().unwrap().id();
        let signature = json!({"key": id, "signature": hex::encode(signed.to_bytes())});
        fs::write(dir.join("release.sig"), signature.to_string()).unwrap();
        fs::write(path, record).unwrap();
    }

    /// Changes a record after it was signed.
    pub fn tamper(&self, release: &ReleaseRef) {
        let dir = self
            .store
            .root()
            .join("releases")
            .join(release.source.as_str());
        let dir = dir
            .join(release.app.as_str())
            .join(release.release.as_str());
        let path = dir.join("release.json");
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("Sunward", "Stolen")).unwrap();
    }

    /// Serves the store until the test process ends, and says how a launcher knows it.
    pub fn serve(&self, name: &str) -> Linked {
        self.serve_at(name, "127.0.0.1:0")
    }

    pub fn serve_at(&self, name: &str, address: &str) -> Linked {
        self.serve_as(name, address, false)
    }

    /// One whose cleanup can be changed from other computers.
    pub fn serve_open(&self, name: &str) -> Linked {
        self.serve_as(name, "127.0.0.1:0", true)
    }

    fn serve_as(&self, name: &str, address: &str, remote_policy: bool) -> Linked {
        let config = Config {
            listen: address.parse().unwrap(),
            access: Access::Unauthenticated,
        };
        let store = Store::open(self.store.root()).unwrap();
        let server = Server::bind(store, config).unwrap();
        let server = server.with_remote_policy(remote_policy);
        let url = format!("http://{}", server.address().unwrap());
        std::thread::spawn(move || server.run());
        let keys = vec![self.store.public_key().unwrap()];
        Linked::new(id(name), url.parse().unwrap(), keys)
    }
}

/// A computer that puts what it publishes into a repository on a small GitHub.
pub struct Apps {
    pub github: github::GitHub,
    pub publisher: Machine,
}

impl Apps {
    pub fn new() -> Self {
        Apps {
            github: github::GitHub::start(),
            publisher: Machine::new(),
        }
    }

    /// How a launcher knows it, under this name.
    pub fn linked(&self, name: &str) -> LinkedRepository {
        LinkedRepository {
            api: self.github.url().parse().unwrap(),
            ..LinkedRepository::new(
                id(name),
                github::REPOSITORY.parse().unwrap(),
                vec![self.publisher.store.public_key().unwrap()],
            )
        }
    }

    /// Publishes a release there, and says what a launcher that calls it `apps` calls that.
    pub fn give(&self, title: &str) -> ReleaseRef {
        let machine = &self.publisher;
        let name = machine.publish(title);
        let source = machine.store.trusted(&name.source).unwrap();
        let release = source.release(&name.app, &name.release).unwrap();
        let dir = machine.dir.path().join(name.release.as_str());
        machine.store.export(&release, &dir).unwrap();
        self.github
            .publish_dir(&tag(&name.app, &name.release), &dir);
        there("apps", &name)
    }
}

/// Asks a repository so often, and no server for longer than a test has.
pub fn asking_every(every: Duration) -> Pace {
    let github = rampe_core::github::Pace {
        patience: Patience {
            answer: Duration::from_secs(2),
            silence: Duration::from_secs(2),
            download: Duration::from_secs(5),
        },
        every,
        rest: Duration::from_millis(20),
        ..Pace::default().github
    };
    Pace {
        calm: Duration::from_millis(50),
        care: Care {
            // The disk that runs these tests may be as full as it likes.
            margin: Margin {
                bytes: 0,
                percent: 0,
            },
            ..Care::default()
        },
        github,
        ..Pace::default()
    }
}

/// As the window does it. What a test expects before that comes at once.
pub fn patiently() -> Pace {
    asking_every(Duration::from_secs(5 * 60))
}

/// A platform that this computer isn't.
pub fn foreign() -> &'static str {
    match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    }
}

/// A program that does this. Written by another process, because one that this process has open
/// while another test starts something couldn't be started for a moment.
pub fn write_program(path: &Path, script: &str) {
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let script = format!("#!/bin/sh\n{script}\n");
    let mut input = child.stdin.take().unwrap();
    input.write_all(script.as_bytes()).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
}

/// An engine and what it says.
pub struct Desk {
    pub engine: Engine,
    pub events: Receiver<Event>,
    pub told: Vec<Notice>,
    /// What it wants a decision about.
    pub leaving: Vec<Leaving>,
    _shell: Option<tempfile::TempDir>,
}

impl Desk {
    pub fn at(root: PathBuf) -> Self {
        Self::with(root, Pace::default())
    }

    pub fn with(root: PathBuf, pace: Pace) -> Self {
        // The shell of whoever runs the tests would read their profile.
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        write_program(&shell, "eval \"$3\"");
        Desk {
            _shell: Some(dir),
            ..Self::with_shell(root, pace, shell)
        }
    }

    pub fn with_shell(root: PathBuf, pace: Pace, shell: PathBuf) -> Self {
        let (engine, events) = Engine::start_with(root, pace, shell);
        Desk {
            engine,
            events,
            told: Vec::new(),
            leaving: Vec::new(),
            _shell: None,
        }
    }

    /// The first data that fits.
    #[track_caller]
    pub fn until(&mut self, what: &str, fits: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let start = Instant::now();
        let mut last = None;
        while start.elapsed() < Duration::from_secs(30) {
            match self.events.try_recv() {
                Ok(Event::Changed(data)) if fits(&data) => return *data,
                Ok(Event::Changed(data)) => last = Some(data),
                Ok(Event::Notice(notice)) => self.told.push(notice),
                Ok(Event::Leaving(leaving)) => self.leaving.push(leaving),
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        panic!("never: {what}\n{:?}\n{last:#?}", self.told);
    }

    #[track_caller]
    pub fn until_told(&mut self, text: &str) {
        let start = Instant::now();
        while !self.told.iter().any(|notice| notice.text.contains(text)) {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "never: {text}\n{:?}",
                self.told
            );
            self.listen();
        }
    }

    /// Takes one thing that the engine says, or waits a moment.
    pub fn listen(&mut self) {
        match self.events.try_recv() {
            Ok(Event::Notice(notice)) => self.told.push(notice),
            Ok(Event::Leaving(leaving)) => self.leaving.push(leaving),
            Ok(Event::Changed(_)) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }

    pub fn play(&self, release: &ReleaseRef, action: &str, variant: Option<&str>) {
        self.engine.send(Intent::Play {
            release: release.clone(),
            action: id(action),
            variant: variant.map(id),
        });
    }
}

pub fn state(data: &Snapshot, release: &ReleaseRef) -> Option<State> {
    data.release(release).map(|r| r.state.clone())
}

/// What a computer that added `machine` as `name` calls a release of it.
pub fn there(name: &str, release: &ReleaseRef) -> ReleaseRef {
    ReleaseRef {
        source: id(name),
        ..release.clone()
    }
}
