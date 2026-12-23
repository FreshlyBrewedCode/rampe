//! Signed releases in a repository on GitHub, against a small GitHub on loopback that lies, breaks
//! off, never ends and says that it was asked too often.

#[path = "common/github.rs"]
mod fake;

use std::fs;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use fake::{Answer, Asked, GitHub, Listed, REPOSITORY};
use jiff::Timestamp;
use rampe_core::ahead::{Care, Margin};
use rampe_core::github::{Pace, Repository, Unfinished, tag};
use rampe_core::keys::PublicKey;
use rampe_core::linked::{Linked, Preparation, SourceChange};
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::report::Sending;
use rampe_core::repositories::{Added, LinkedRepository};
use rampe_core::run;
use rampe_core::server::Patience;
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::sync::{self, Follow, Synced};
use rampe_core::token::Token;
use rampe_core::{Kind, Result, publish};
use serde_json::{Value, json};

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

/// A machine that publishes.
struct Machine {
    dir: tempfile::TempDir,
    store: Store,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        store.create_key().unwrap();
        Machine { dir, store }
    }

    fn publish(&self, app: &str, title: &str) -> Release {
        let project = self.dir.path().join(format!("project-{app}"));
        let out = project.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("app"), "#!/bin/sh\ncat data\n").unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        fs::set_permissions(out.join("app"), mode).unwrap();
        fs::write(out.join("data"), title).unwrap();
        let target = Target::current();
        let manifest = format!(
            "[app]\nid = \"{app}\"\nname = \"Demo\"\n[build.{target}]\noutput = \"out\"\n\
             [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n"
        );
        fs::write(project.join("rampe.toml"), manifest).unwrap();
        let plan = publish::plan(publish::Request {
            manifest: project.join("rampe.toml"),
            title: Some(title.to_owned()),
            ..publish::Request::default()
        });
        publish::publish(&self.store, &plan.unwrap(), &mut |_| {}).unwrap()
    }

    fn export(&self, release: &Release) -> PathBuf {
        let dir = self.dir.path().join(release.record().release.as_str());
        if !dir.exists() {
            self.store.export(release, &dir).unwrap();
        }
        dir
    }

    /// Publishes it to GitHub too.
    fn give(&self, github: &GitHub, title: &str) -> Release {
        let release = self.publish("demo", title);
        github.publish_dir(&tag_of(&release), &self.export(&release));
        release
    }

    fn key(&self) -> PublicKey {
        self.store.public_key().unwrap()
    }
}

/// Tries again while something is in use. Another test that starts a program at this moment has a
/// copy of every lock for as long as that takes.
fn when_free<T>(mut change: impl FnMut() -> Result<T>) -> T {
    let start = Instant::now();
    loop {
        match change() {
            Err(e) if e.kind == Kind::Busy && start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => return other.unwrap(),
        }
    }
}

fn tag_of(release: &Release) -> String {
    tag(&release.record().app.id, &release.record().release)
}

fn sha(release: &Release) -> String {
    release.record().payloads[0].sha256.to_string()
}

struct Launcher {
    _dir: tempfile::TempDir,
    store: Store,
}

impl Launcher {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        Launcher { _dir: dir, store }
    }

    fn states(&self, name: &str) -> Vec<State> {
        let listing = self.store.trusted(&id(name)).unwrap().releases().unwrap();
        assert!(listing.refused.is_empty(), "{:?}", listing.refused);
        let releases = listing.releases.iter();
        let state = |r| self.store.state(r, &Target::current());
        releases.map(state).collect()
    }

    fn titles(&self, name: &str) -> Vec<String> {
        let listing = self.store.trusted(&id(name)).unwrap().releases().unwrap();
        let releases = listing.releases.iter();
        releases.map(|r| r.record().title.clone()).collect()
    }
}

fn linked(name: &str, github: &GitHub, machine: &Machine) -> LinkedRepository {
    LinkedRepository {
        api: github.url().parse().unwrap(),
        ..LinkedRepository::new(id(name), REPOSITORY.parse().unwrap(), vec![machine.key()])
    }
}

/// Nobody waits in a test.
fn pace() -> Pace {
    let second = Duration::from_secs(1);
    Pace {
        patience: Patience {
            answer: second,
            silence: second,
            download: 2 * second,
        },
        every: Duration::from_millis(100),
        rest: Duration::from_millis(10),
        missing_rest: Duration::from_millis(1),
        ..Pace::default()
    }
}

fn follow(linked: &LinkedRepository) -> Follow {
    Follow::at_pace(linked.clone(), pace())
}

/// All that a test needs, with the repository added as `apps`.
struct Scene {
    github: GitHub,
    machine: Machine,
    launcher: Launcher,
    linked: LinkedRepository,
}

impl Scene {
    fn new() -> Self {
        let github = GitHub::start();
        let machine = Machine::new();
        let launcher = Launcher::new();
        let linked = linked("apps", &github, &machine);
        launcher.store.add_repository(&linked).unwrap();
        Scene {
            github,
            machine,
            launcher,
            linked,
        }
    }

    fn give(&self, title: &str) -> Release {
        self.machine.give(&self.github, title)
    }

    fn follow(&self) -> Follow {
        follow(&self.linked)
    }

    fn sync(&self) -> Result<Synced> {
        self.follow().next(&self.launcher.store)
    }

    fn states(&self) -> Vec<State> {
        self.launcher.states("apps")
    }

    /// A release as the launcher knows it.
    fn known(&self, release: &Release) -> Release {
        let record = release.record();
        let source = self.launcher.store.trusted(&id("apps")).unwrap();
        source.release(&record.app.id, &record.release).unwrap()
    }

    fn download(&self, release: &Release) -> Result<()> {
        let source = self
            .linked
            .online_with(&self.launcher.store, pace().patience);
        self.launcher.store.download(
            &source,
            &self.known(release),
            &Target::current(),
            &mut |_| ControlFlow::Continue(()),
        )
    }

    /// Fails to download it and shows that nothing of it can be started.
    #[track_caller]
    fn refuses_download(&self, release: &Release, kind: Kind) -> String {
        let error = self.download(release).unwrap_err();
        assert_eq!(error.kind, kind, "{error}");
        assert_eq!(self.states(), [State::Available]);
        let store = &self.launcher.store;
        let source = store.trusted(&id("apps")).unwrap();
        let build = store.prepare(&source, &self.known(release), &Target::current());
        assert!(build.is_err());
        error.message
    }

    /// Changes the files of the only release on GitHub.
    fn change(&self, change: impl FnOnce(&mut Listed)) {
        self.github.change(|releases| change(&mut releases[0]));
    }
}

#[test]
fn a_release_travels_through_a_repository_and_runs() {
    let scene = Scene::new();
    assert!(scene.sync().unwrap().new.is_empty());
    let one = scene.give("One");
    // What else is in the repository says nothing.
    for tag in [
        "v1.0",
        "rampe/demo",
        "rampe/De mo/x",
        "rampe/demo/a/b",
        "rampe//x",
        "rampe/demo/..",
    ] {
        scene
            .github
            .publish(tag, vec![("file".into(), b"x".to_vec())]);
    }
    scene.github.asked();
    let synced = scene.sync().unwrap();
    assert_eq!(synced.new.len(), 1);
    assert_eq!(synced.new[0].record(), one.record());
    assert!(synced.refused.is_empty() && synced.unfinished.is_none());
    assert_eq!(scene.states(), [State::Available]);
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);

    let asked = scene.github.asked();
    let (storage, api): (Vec<_>, Vec<_>) = asked.into_iter().partition(|a| a.to_storage);
    assert_eq!(storage.len(), 3);
    for asked in &api {
        assert_eq!(asked.headers["x-github-api-version"], "2026-03-10");
        assert!(asked.path.starts_with("/repos/owner/apps/releases"));
        assert!(!asked.headers["user-agent"].is_empty());
    }
    for asked in api.iter().chain(&storage) {
        assert!(!asked.headers.contains_key("authorization"), "{asked:?}");
    }
    for asked in &storage {
        assert!(!asked.headers.keys().any(|name| name.contains("github")));
    }

    // Its run says where the release was, and stays here.
    let store = &scene.launcher.store;
    let release = scene.known(&one);
    let source = store.trusted(&id("apps")).unwrap();
    let build = store
        .prepare(&source, &release, &Target::current())
        .unwrap();
    let request = run::Request {
        note: Some("fine".into()),
        ..run::Request::default()
    };
    let running = run::start(store, build, request, None).unwrap();
    let run = running.wait(&AtomicBool::new(false)).unwrap();
    assert_eq!(run.repository, Some(REPOSITORY.parse().unwrap()));
    assert_eq!(
        (&run.report, &run.note_report),
        (&Sending::Off, &Sending::Off)
    );
    assert!(run.why_it_stays().unwrap().contains("GitHub"));
    assert_eq!(store.send_report(&run.run).unwrap_err().kind, Kind::Invalid);
    let run = store.set_note(&run.run, "still fine").unwrap();
    assert_eq!(run.note_report, Sending::Off);

    // A build server with the same key and even the same name gets nothing of it either.
    when_free(|| store.remove_added(&id("apps")));
    let url = "http://127.0.0.1:9".parse().unwrap();
    let server = Linked::new(id("apps"), url, vec![scene.machine.key()]);
    store.add_source(&server).unwrap();
    assert_eq!(store.send_report(&run.run).unwrap_err().kind, Kind::Invalid);
    let run = store.set_note(&run.run, "again").unwrap();
    assert_eq!(run.note_report, Sending::Off);
    let sent = store.send_all(&id("apps"), rampe_core::report::Effort::TooOldToo);
    assert!(sent.unwrap().is_empty());
}

#[test]
fn an_export_has_everything_and_checks_it() {
    let machine = Machine::new();
    let release = machine.publish("demo", "One");
    let dir = machine.dir.path().join("export");
    let exported = machine.store.export(&release, &dir).unwrap();
    let mut names: Vec<_> = exported
        .files
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    assert_eq!(names, ["release.json", "release.sig", &sha(&release)]);
    assert!(!exported.has_source);
    for (name, size) in &exported.files {
        assert_eq!(fs::metadata(dir.join(name)).unwrap().len(), *size);
    }
    names.sort();
    let mut there: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    there.sort();
    assert_eq!(there, names);

    // The same build for two platforms is one file.
    let manifest = machine.dir.path().join("project-demo/rampe.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    let foreign = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    };
    let more = format!("[build.{foreign}]\noutput = \"out\"\n[[action]]");
    let text = text.replace("[[action]]", &more);
    fs::write(
        &manifest,
        format!("{text}run.{foreign}.command = [\"app\"]\n"),
    )
    .unwrap();
    let plan = publish::plan(publish::Request {
        manifest,
        ..publish::Request::default()
    });
    let both = publish::publish(&machine.store, &plan.unwrap(), &mut |_| {}).unwrap();
    assert_eq!(both.record().payloads.len(), 2);
    let to = machine.dir.path().join("both");
    assert_eq!(machine.store.export(&both, &to).unwrap().files.len(), 3);

    // Never over something, and never something incomplete or changed.
    let again = machine.store.export(&release, &dir).unwrap_err();
    assert_eq!(again.kind, Kind::Invalid);
    let blob = machine.store.root().join("blobs").join(sha(&release));
    let bytes = fs::read(&blob).unwrap();
    let mut changed = bytes.clone();
    changed[20] ^= 1;
    let fails = |kind| {
        let to = machine.dir.path().join("another");
        let error = machine.store.export(&release, &to).unwrap_err();
        assert_eq!(error.kind, kind, "{error}");
        let left = fs::read_dir(machine.dir.path()).unwrap();
        let left = left.filter(|e| {
            let name = e.as_ref().unwrap().file_name();
            name.to_str().unwrap().contains("another")
        });
        assert_eq!(left.count(), 0);
    };
    fs::write(&blob, changed).unwrap();
    fails(Kind::Refused);
    fs::remove_file(&blob).unwrap();
    fails(Kind::Unavailable);
}

/// Each of these is one release, and none of them ever counts.
#[test]
fn a_release_that_is_not_what_it_says_is_refused() {
    let stranger = Machine::new();
    type Change = Box<dyn Fn(&mut Listed)>;
    let asset = |name: &str, change: fn(&mut fake::Asset)| -> Change {
        let name = name.to_owned();
        Box::new(move |listed| change(listed.asset(&name)))
    };
    let foreign = stranger.publish("demo", "Foreign");
    let foreign = stranger.export(&foreign);
    let cases: Vec<(&str, Change, &str)> = vec![
        (
            "another app",
            Box::new(|l| l.tag = l.tag.replace("demo", "other")),
            "other",
        ),
        ("another release", Box::new(|l| l.tag.push('0')), ""),
        (
            "changed",
            asset("release.json", |a| a.bytes[20] ^= 1),
            "signature",
        ),
        (
            "bad signature",
            asset("release.sig", |a| {
                let at = a.bytes.len() - 5;
                a.bytes[at] = if a.bytes[at] == b'0' { b'1' } else { b'0' };
            }),
            "signature",
        ),
        (
            "another key",
            Box::new(move |l| {
                for name in ["release.json", "release.sig"] {
                    let bytes = fs::read(foreign.join(name)).unwrap();
                    let asset = l.asset(name);
                    asset.size = bytes.len() as u64;
                    asset.bytes = bytes;
                }
            }),
            "key",
        ),
        (
            "no signature",
            Box::new(|l| l.assets.retain(|a| a.name != "release.sig")),
            "no file `release.sig`",
        ),
        (
            "no record",
            Box::new(|l| l.assets.retain(|a| a.name != "release.json")),
            "no file `release.json`",
        ),
        (
            "larger than any record",
            asset("release.json", |a| a.size = 100_000_000),
            "larger than",
        ),
        (
            "smaller than announced",
            asset("release.json", |a| a.size += 1),
            "another size",
        ),
        (
            "one name twice",
            Box::new(|l| {
                let copy = l.assets[0].clone();
                l.assets.push(fake::Asset { id: 999, ..copy });
            }),
            "two files with the name",
        ),
        (
            "too many files",
            Box::new(|l| {
                let copy = l.assets[0].clone();
                let more = (0..5).map(|n| fake::Asset {
                    id: 900 + n,
                    name: format!("more-{n}"),
                    ..copy.clone()
                });
                l.assets.extend(more);
            }),
            "at most 7",
        ),
    ];
    for (what, change, reason) in cases {
        let scene = Scene::new();
        scene.give("One");
        scene.change(|listed| change(listed));
        let mut follow = scene.follow();
        let synced = follow.next(&scene.launcher.store).unwrap();
        assert_eq!((synced.new.len(), synced.refused.len()), (0, 1), "{what}");
        let refused = &synced.refused[0];
        assert!(
            refused.reason.contains(reason),
            "{what}: {}",
            refused.reason
        );
        assert!(scene.launcher.store.release_refs().unwrap().is_empty());

        // It costs nothing more as long as it stays like that, and is still said.
        scene.github.asked();
        scene.give("Two");
        let synced = follow.next(&scene.launcher.store).unwrap();
        assert_eq!((synced.new.len(), synced.refused.len()), (1, 1), "{what}");
        let asked = scene.github.asked();
        let files = asked.iter().filter(|a| a.path.contains("/assets/"));
        assert_eq!(files.count(), 2, "{what}: {asked:#?}");
        assert_eq!(scene.launcher.titles("apps"), ["Two"]);
    }
}

#[test]
fn a_record_that_is_larger_than_announced_is_not_read() {
    let scene = Scene::new();
    scene.give("One");
    scene.change(|listed| listed.asset("release.json").size -= 1);
    let synced = scene.sync().unwrap();
    assert_eq!((synced.new.len(), synced.refused.len()), (0, 1));
    assert!(scene.launcher.store.release_refs().unwrap().is_empty());
}

#[test]
fn two_releases_with_one_tag_are_none() {
    let scene = Scene::new();
    let one = scene.give("One");
    let two = scene.machine.publish("demo", "Two");
    scene
        .github
        .publish_dir(&tag_of(&one), &scene.machine.export(&two));
    let synced = scene.sync().unwrap();
    assert_eq!((synced.new.len(), synced.refused.len()), (0, 1));
    assert!(synced.refused[0].reason.contains("two GitHub releases"));
}

#[test]
fn a_file_that_is_not_the_signed_one_never_runs() {
    let scene = Scene::new();
    let one = scene.give("One");
    let hash = sha(&one);
    scene.sync().unwrap();
    let honest = scene.machine.export(&one);
    let honest = fs::read(honest.join(&hash)).unwrap();

    scene.change(|l| l.asset(&hash).bytes[30] ^= 1);
    let message = scene.refuses_download(&one, Kind::Refused);
    assert!(message.contains("SHA-256"), "{message}");

    // Another size in the list.
    scene.change(|l| {
        let asset = l.asset(&hash);
        asset.bytes = honest.clone();
        asset.size += 1;
    });
    let message = scene.refuses_download(&one, Kind::Refused);
    assert!(message.contains("in the signed record"), "{message}");

    // The right one in the list, and then more or less than that.
    for change in [1, -1_isize] {
        scene.change(|l| {
            let asset = l.asset(&hash);
            asset.size = honest.len() as u64;
            asset.bytes = honest.clone();
            asset
                .bytes
                .resize(honest.len().strict_add_signed(change), 0);
        });
        let error = scene.download(&one).unwrap_err();
        assert!(
            matches!(error.kind, Kind::Refused | Kind::Unreachable),
            "{error}"
        );
        assert_eq!(scene.states(), [State::Available]);
    }

    // One that isn't there any more has expired.
    scene.change(|l| l.assets.retain(|a| a.name != hash));
    let error = scene.download(&one).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable, "{error}");
    scene.sync().unwrap();
    assert_eq!(scene.states(), [State::Expired]);

    scene.github.change(|releases| releases.clear());
    scene
        .github
        .publish_dir(&tag_of(&one), &scene.machine.export(&one));
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);
}

#[test]
fn a_download_goes_on_where_it_stopped() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let hash = sha(&one);
    let bytes = fs::read(scene.machine.export(&one).join(&hash)).unwrap();
    let partial = scene.launcher.store.root().join("partial");
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join(&hash), &bytes[..40]).unwrap();
    scene.github.asked();
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);
    let asked = scene.github.asked();
    let (storage, api): (Vec<_>, Vec<_>) = asked.into_iter().partition(|a| a.to_storage);
    assert_eq!(storage[0].headers["range"], "bytes=40-");
    assert!(api.iter().all(|a| !a.headers.contains_key("range")));
}

/// GitHub's documentation says that it can also hand out a file itself.
#[test]
fn a_file_can_come_without_a_redirect() {
    let scene = Scene::new();
    let one = scene.give("One");
    let github = scene.github.clone();
    let files = scene.machine.export(&one);
    let mut by_id = Vec::new();
    github.change(|releases| {
        by_id.extend(releases[0].assets.iter().map(|a| (a.id, a.name.clone())));
    });
    github.lie(move |asked| {
        let (_, asset) = asked.path.split_once("/assets/")?;
        let (_, name) = by_id.iter().find(|(id, _)| id.to_string() == asset)?;
        Some(Answer::new(200).body(fs::read(files.join(name)).unwrap()))
    });
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);
    assert!(scene.github.asked().iter().all(|a| !a.to_storage));
}

/// The address of a file is followed once, and only where it may lead.
#[test]
fn a_redirect_leads_nowhere_else() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let (api, storage) = (scene.github.api, scene.github.storage);
    let port = api.port();
    let wrong = [
        "http://attacker.example/file",
        "http://10.0.0.1/file",
        "ftp://127.0.0.1/file",
        "/file/1",
        "//127.0.0.1/file",
        "file:///etc/passwd",
        "https://someone@127.0.0.1/file",
        "https://",
        "not an address",
        "",
        &format!("http://{api}/repos/owner/apps/releases"),
        &format!("http://localhost:{port}@{api}/"),
        &format!("https://127.0.0.1:{port}/file"),
        &format!("http://{storage}/{}", "x".repeat(9000)),
    ]
    .map(str::to_owned);
    for to in wrong {
        let location = to.clone();
        scene.github.lie(move |asked| {
            let is_file = !asked.to_storage && asked.path.contains("/assets/");
            is_file.then(|| Answer::redirect(&location))
        });
        scene.github.asked();
        let message = scene.refuses_download(&one, Kind::Unreachable);
        let asked = scene.github.asked();
        // The release by its tag, and its file. Nothing after that.
        assert_eq!(asked.len(), 2, "{to}: {message}\n{asked:#?}");
        assert!(!message.contains(&to) || to.is_empty(), "{message}");
    }

    // Without an address, and with one that leads on.
    scene
        .github
        .lie(|asked| asked.path.contains("/assets/").then(|| Answer::new(302)));
    scene.refuses_download(&one, Kind::Unreachable);
    let next = format!("http://{storage}/file/1");
    for status in [301, 302, 303, 307, 308] {
        let next = next.clone();
        scene.github.lie(move |asked| {
            let answer = Answer::new(status).header("Location", &next);
            asked.to_storage.then_some(answer)
        });
        scene.github.asked();
        let message = scene.refuses_download(&one, Kind::Unreachable);
        assert!(message.contains("not followed"), "{message}");
        assert_eq!(scene.github.asked().len(), 3);
    }
    scene.github.be_honest();
    scene.download(&one).unwrap();
}

#[test]
fn a_moved_repository_is_not_followed() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let target = format!("http://{}/file/1", scene.github.storage);
    for status in [301, 302, 303, 307, 308] {
        let target = target.clone();
        scene
            .github
            .lie(move |_| Some(Answer::new(status).header("Location", &target)));
        scene.github.asked();
        let error = scene.sync().unwrap_err();
        assert_eq!(error.kind, Kind::Unreachable);
        assert!(error.message.contains("add it again"), "{error}");
        assert_eq!(scene.github.asked().len(), 1);
        if matches!(status, 301 | 308) {
            let message = scene.refuses_download(&one, Kind::Unreachable);
            assert!(message.contains("add it again"), "{message}");
        }
    }
    assert_eq!(scene.states(), [State::Available]);
}

#[test]
fn a_private_repository_is_said_to_be_one() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    scene
        .github
        .lie(|_| Some(Answer::new(404).body(r#"{"message": "Not Found"}"#)));
    let error = scene.sync().unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    let words = "not found, or private";
    assert!(error.message.contains(words), "{error}");
    assert!(error.message.contains("rampe source token apps"), "{error}");
    // Nothing has expired because of that.
    let message = scene.refuses_download(&one, Kind::Unreachable);
    assert!(message.contains(words), "{message}");
}

#[test]
fn answers_that_are_no_list_are_errors() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let entry = json!({"tag_name": "v1", "assets": []});
    let many = Value::from(vec![entry.clone(); 101]);
    let answers = [
        Answer::json(&json!({"message": "hello"})),
        Answer::new(200).body("<html>"),
        Answer::new(200).body(""),
        Answer::new(200).body([0xff, 0xfe]),
        Answer::json(&many),
        Answer::json(&json!([{"tag_name": "v1", "assets": [{"id": -1, "name": "a", "size": 1}]}])),
        Answer::json(
            &json!([{"tag_name": "v1", "assets": [{"id": "1/../x", "name": "a", "size": 1}]}]),
        ),
        Answer::new(200).body(format!("[{}]", " ".repeat(17 * 1024 * 1024))),
        Answer::json(&json!([entry])).stalling(),
        // Nobody sent a mark that it could be about.
        Answer::new(304).body(""),
        Answer::new(500),
        Answer::new(410),
        Answer::new(401),
        Answer::new(403).body(r#"{"message": "Repository access blocked"}"#),
    ];
    for answer in answers {
        let shown = format!("{:.200}", format!("{answer:?}"));
        scene.github.lie(move |_| Some(answer.clone()));
        let start = Instant::now();
        let error = scene.sync().unwrap_err();
        let is_usual = matches!(error.kind, Kind::Unreachable | Kind::Refused);
        assert!(is_usual, "{shown}: {error}");
        assert!(start.elapsed() < Duration::from_secs(5), "{shown}");
        assert_eq!(scene.states(), [State::Available]);
    }
    scene.github.be_honest();
    scene.download(&one).unwrap();
}

/// Answers the list with this page, and everything else honestly.
fn pages(github: &GitHub, page: impl Fn(usize) -> (Value, bool) + Send + Sync + 'static) {
    github.lie(move |asked| {
        let (_, number) = asked.path.split_once("&page=")?;
        let (entries, more) = page(number.parse().unwrap());
        let answer = Answer::json(&entries);
        Some(match more {
            true => answer.header("Link", "<https://attacker.example>; rel=\"next\""),
            false => answer,
        })
    });
}

fn unknown(name: &str) -> Value {
    json!({"tag_name": name, "assets": []})
}

/// A list that ends too early or never says nothing about what isn't in it.
#[test]
fn only_a_whole_list_says_what_is_gone() {
    let scene = Scene::new();
    let [one, _two] = ["One", "Two"].map(|title| scene.give(title));
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    let states = [State::Available, State::Ready];
    assert_eq!(scene.states(), states);
    let unfinished = || {
        scene.github.asked();
        let synced = scene.sync().unwrap();
        assert_eq!(scene.states(), states);
        (synced.unfinished.unwrap(), scene.github.asked().len())
    };

    // Never ends.
    pages(&scene.github, |page| {
        let entries = (0..100).map(|n| unknown(&format!("v{page}.{n}")));
        (entries.collect(), true)
    });
    assert_eq!(unfinished(), (Unfinished::TooMany, 10));
    // The same without saying that there is more.
    pages(&scene.github, |page| {
        let entries = (0..100).map(|n| unknown(&format!("v{page}.{n}")));
        (entries.collect(), false)
    });
    assert_eq!(unfinished(), (Unfinished::TooMany, 10));
    // Repeats itself.
    pages(&scene.github, |_| {
        let entries = (0..100).map(|n| unknown(&format!("v{n}")));
        (entries.collect(), true)
    });
    assert_eq!(unfinished(), (Unfinished::Unsteady, 2));
    // Moves while it is read.
    pages(&scene.github, |page| match page {
        1 => (json!([unknown("v1"), unknown("v2")]), true),
        _ => (json!([unknown("v2"), unknown("v3")]), false),
    });
    assert_eq!(unfinished(), (Unfinished::Unsteady, 2));
    // Nothing in it, again and again.
    pages(&scene.github, |_| (json!([]), true));
    assert_eq!(unfinished(), (Unfinished::TooMany, 10));

    // This is what it looks like when they are really gone.
    pages(&scene.github, |_| (json!([]), false));
    let synced = scene.sync().unwrap();
    assert!(synced.unfinished.is_none());
    assert_eq!(scene.states(), [State::Ready]);
}

#[test]
fn a_look_ends_after_its_time() {
    let scene = Scene::new();
    scene.give("One");
    scene.sync().unwrap();
    let states = scene.states();
    scene.github.change(|releases| releases.clear());
    pages(&scene.github, |page| {
        std::thread::sleep(Duration::from_millis(300));
        let entries = (0..100).map(|n| unknown(&format!("v{page}.{n}")));
        (entries.collect(), true)
    });
    let time = Duration::from_millis(700);
    let mut follow = Follow::at_pace(scene.linked.clone(), Pace { time, ..pace() });
    let synced = follow.next(&scene.launcher.store).unwrap();
    assert_eq!(synced.unfinished, Some(Unfinished::OutOfTime));
    assert_eq!(scene.states(), states);
    assert!(scene.github.asked().len() < 10);
}

#[test]
fn more_than_one_page_is_read() {
    let scene = Scene::new();
    let one = scene.give("One");
    for n in 0..150 {
        scene.github.publish(&format!("v{n}"), Vec::new());
    }
    scene.give("Two");
    let mut follow = scene.follow();
    let store = &scene.launcher.store;
    let synced = follow.next(store).unwrap();
    assert_eq!((synced.new.len(), synced.unfinished), (2, None));
    // One that is only on the second page isn't gone, and a new one costs what it has to.
    scene.github.asked();
    scene.give("Three");
    assert_eq!(follow.next(store).unwrap().new.len(), 1);
    assert_eq!(scene.launcher.titles("apps"), ["Three", "Two", "One"]);
    scene.download(&one).unwrap();
}

#[test]
fn nothing_new_costs_one_short_answer() {
    let scene = Scene::new();
    scene.give("One");
    let store = &scene.launcher.store;
    let mut follow = scene.follow();
    follow.next(store).unwrap();
    let asked = scene.github.asked();
    assert!(!asked[0].headers.contains_key("if-none-match"));
    let answered = follow.answered().unwrap();
    std::thread::scope(|scope| {
        let watching = scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
            let asked = scene.github.asked();
            scene.give("Two");
            asked
        });
        // Nothing before there is something.
        assert_eq!(follow.next(store).unwrap().new.len(), 1);
        let asked = watching.join().unwrap();
        assert!(asked.len() > 1, "{asked:?}");
        for asked in asked {
            assert!(asked.path.contains("page=1"));
            assert!(asked.headers.contains_key("if-none-match"));
        }
    });
    assert!(follow.answered().unwrap() > answered);
}

/// All of the list is looked at now and then, because its order isn't promised.
#[test]
fn what_goes_from_a_later_page_shows() {
    let scene = Scene::new();
    scene.give("One");
    for n in 0..100 {
        scene.github.publish(&format!("v{n}"), Vec::new());
    }
    let store = &scene.launcher.store;
    let all = Duration::from_millis(500);
    let mut follow = Follow::at_pace(scene.linked.clone(), Pace { all, ..pace() });
    assert_eq!(follow.next(store).unwrap().new.len(), 1);
    // The first page is as before then, also its words about a second one.
    scene.github.lie({
        let github = scene.github.clone();
        move |asked| {
            let first = asked.path.ends_with("page=1");
            first.then(|| Answer {
                status: 304,
                ..github.honest(asked).body("")
            })
        }
    });
    scene.github.change(|releases| {
        releases.pop();
    });
    follow.next(store).unwrap();
    assert!(store.release_refs().unwrap().is_empty());
}

fn limited(status: u16, headers: &[(&str, String)]) -> Answer {
    let answer = Answer::new(status).body(r#"{"message": "API rate limit exceeded"}"#);
    let add = |answer: Answer, (name, value): &(&str, String)| answer.header(name, value);
    headers.iter().fold(answer, add)
}

/// GitHub names the time in many ways, or doesn't. It is left alone for a while in each case, and
/// never for longer than an hour.
#[test]
fn asking_too_often_is_a_state_and_no_error() {
    let scene = Scene::new();
    scene.give("One");
    scene.sync().unwrap();
    let now = Timestamp::now().as_second();
    let zero = ("x-ratelimit-remaining", "0".to_owned());
    let reset = |at: String| ("x-ratelimit-reset", at);
    type Headers = Vec<(&'static str, String)>;
    let cases: Vec<(u16, Headers, i64)> = vec![
        (
            403,
            vec![zero.clone(), reset((now + 1200).to_string())],
            1200,
        ),
        (
            429,
            vec![zero.clone(), reset((now + 1200).to_string())],
            1200,
        ),
        (429, vec![("retry-after", "300".into())], 300),
        (403, vec![("retry-after", "300".into())], 300),
        // Far away, over, missing, and no number.
        (403, vec![zero.clone(), reset("99999999999".into())], 3600),
        (403, vec![zero.clone(), reset(i64::MAX.to_string())], 3600),
        (403, vec![zero.clone(), reset((now - 9000).to_string())], 60),
        (
            403,
            vec![zero.clone(), reset("-9223372036854775808".into())],
            60,
        ),
        (403, vec![zero.clone()], 60),
        (403, vec![zero.clone(), reset("soon".into())], 60),
        (403, vec![], 60),
        (429, vec![], 60),
        (
            429,
            vec![("retry-after", "99999999999999999999".into())],
            60,
        ),
        (
            429,
            vec![("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT".into())],
            60,
        ),
        (429, vec![("retry-after", "999999".into())], 3600),
        (429, vec![("retry-after", "0".into())], 60),
    ];
    for (status, headers, expected) in cases {
        let answer = limited(status, &headers);
        scene.github.lie(move |_| Some(answer.clone()));
        let synced = scene.sync().unwrap();
        let Some(Unfinished::AskedTooOften { until }) = synced.unfinished else {
            panic!("{headers:?}: {synced:?}");
        };
        let seconds = until.as_second() - Timestamp::now().as_second();
        assert!(
            (expected - 10..=expected + 1).contains(&seconds),
            "{headers:?}: {seconds}"
        );
        assert_eq!(scene.states(), [State::Available]);
    }
}

#[test]
fn a_limit_in_between_keeps_what_was_learned_and_is_respected() {
    let scene = Scene::new();
    let releases = ["One", "Two", "Three"].map(|title| scene.give(title));
    let count = std::sync::atomic::AtomicUsize::new(0);
    scene.github.lie(move |asked| {
        let is_file = !asked.to_storage && asked.path.contains("/assets/");
        let number = count.fetch_add(usize::from(is_file), std::sync::atomic::Ordering::Relaxed);
        (is_file && number >= 2).then(|| limited(403, &[("x-ratelimit-remaining", "0".into())]))
    });
    let store = &scene.launcher.store;
    let mut follow = scene.follow();
    let synced = follow.next(store).unwrap();
    assert!(matches!(
        synced.unfinished,
        Some(Unfinished::AskedTooOften { .. })
    ));
    assert_eq!((synced.new.len(), scene.states().len()), (1, 1));

    // Nobody asks before the time is over. Removing the source still ends it.
    scene.github.asked();
    std::thread::scope(|scope| {
        let removing = scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(1500));
            let asked = scene.github.asked();
            store.remove_added(&id("apps")).unwrap();
            (asked.len(), Instant::now())
        });
        let error = follow.next(store).unwrap_err();
        assert_eq!(error.kind, Kind::NotFound);
        let (asked, removed) = removing.join().unwrap();
        assert!(asked == 0 && removed.elapsed() < Duration::from_secs(3));
    });

    store.add_repository(&scene.linked).unwrap();
    scene.github.be_honest();
    assert_eq!(scene.sync().unwrap().new.len(), 3);
    // A download has nobody who waits for it, so there it is an error that says when.
    scene.github.lie(|_| Some(limited(429, &[])));
    let error = scene.download(&releases[0]).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable);
    assert!(error.message.contains("asked too often"), "{error}");
}

/// After an error the rest of a list is still read, also if the list itself is as before.
#[test]
fn an_error_in_between_loses_nothing() {
    let scene = Scene::new();
    scene.give("One");
    let store = &scene.launcher.store;
    let mut follow = scene.follow();
    scene
        .github
        .lie(|asked| asked.path.contains("/assets/").then(|| Answer::new(500)));
    assert_eq!(follow.next(store).unwrap_err().kind, Kind::Unreachable);
    scene.github.be_honest();
    assert_eq!(follow.next(store).unwrap().new.len(), 1);
}

fn server(name: &str, machine: &Machine) -> Linked {
    let url = "http://127.0.0.1:9".parse().unwrap();
    Linked::new(id(name), url, vec![machine.key()])
}

#[test]
fn names_are_unique_among_all_kinds() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let other = Machine::new();
    store.add_source(&server("lab", &other)).unwrap();
    let again = LinkedRepository {
        name: id("lab"),
        ..scene.linked.clone()
    };
    let local = LinkedRepository {
        name: id("local"),
        ..scene.linked.clone()
    };
    let no_key = LinkedRepository {
        name: id("new"),
        keys: Vec::new(),
        ..scene.linked.clone()
    };
    for bad in [&scene.linked, &again, &local, &no_key] {
        assert_eq!(store.add_repository(bad).unwrap_err().kind, Kind::Invalid);
    }
    let taken = store.add_source(&server("apps", &other)).unwrap_err();
    assert_eq!(taken.kind, Kind::Invalid);
    for (from, to) in [
        ("lab", "apps"),
        ("apps", "lab"),
        ("apps", "local"),
        ("apps", "apps"),
    ] {
        let error = store.rename_added(&id(from), &id(to)).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid, "{from} {to}: {error}");
    }
    assert_eq!(
        store
            .rename_source(&id("lab"), &id("apps"))
            .unwrap_err()
            .kind,
        Kind::Invalid
    );
    let missing = store.rename_added(&id("nobody"), &id("new")).unwrap_err();
    assert_eq!(missing.kind, Kind::NotFound);
    let names: Vec<_> = store
        .all_added()
        .unwrap()
        .iter()
        .map(|a| a.name().to_string())
        .collect();
    assert_eq!(names, ["apps", "lab"]);
    // The one for build servers knows nothing of it.
    assert_eq!(store.sources().unwrap().len(), 1);
    assert_eq!(store.source(&id("apps")).unwrap_err().kind, Kind::NotFound);
}

#[test]
fn a_repository_is_renamed_with_everything_and_removed_with_its_releases() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    let source = store.trusted(&id("apps")).unwrap();
    let build = store
        .prepare(&source, &scene.known(&one), &Target::current())
        .unwrap();
    let running = run::start(store, build, run::Request::default(), None).unwrap();
    let run = running.wait(&AtomicBool::new(false)).unwrap();

    let mut follow = scene.follow();
    let Added::GitHub(new) = when_free(|| store.rename_added(&id("apps"), &id("games"))) else {
        panic!("it is no build server");
    };
    assert_eq!(
        new,
        LinkedRepository {
            name: id("games"),
            ..scene.linked.clone()
        }
    );
    assert_eq!(scene.launcher.states("games"), [State::Ready]);
    assert_eq!(
        store.run(run.run.as_str()).unwrap().release.source,
        id("games")
    );
    assert_eq!(follow.next(store).unwrap_err().kind, Kind::NotFound);
    assert!(!store.root().join("github/rename.json").exists());
    assert_eq!(sync::sync(store, &new).unwrap().new.len(), 0);

    let kept = store.release_refs().unwrap().remove(0);
    store.set_pinned(&kept, true).unwrap();
    assert_eq!(
        store.remove_added(&id("games")).unwrap_err().kind,
        Kind::Busy
    );
    store.set_pinned(&kept, false).unwrap();
    when_free(|| store.remove_added(&id("games")));
    assert!(store.all_added().unwrap().is_empty());
    assert!(store.release_refs().unwrap().is_empty());
    assert_eq!(sync::sync(store, &new).unwrap_err().kind, Kind::NotFound);
    assert!(store.release_refs().unwrap().is_empty());
    assert_eq!(
        store.run(run.run.as_str()).unwrap().repository,
        run.repository
    );
}

/// A new repository under a used name has nothing of the old one.
#[test]
fn a_name_that_was_used_starts_empty() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    // Somebody removed it here, so it isn't offered again under that name.
    store.remove(&ReleaseRef::from(&scene.known(&one))).unwrap();
    store.remove_added(&id("apps")).unwrap();

    let (github, machine) = (GitHub::start(), Machine::new());
    let other = linked("apps", &github, &machine);
    store.add_repository(&other).unwrap();
    machine.give(&github, "Other");
    follow(&other).next(store).unwrap();
    assert_eq!(scene.launcher.titles("apps"), ["Other"]);
    // An answer for the old one changes nothing.
    assert_eq!(scene.sync().unwrap_err().kind, Kind::NotFound);
    assert_eq!(scene.launcher.titles("apps"), ["Other"]);
}

/// Only its key decides, whoever signs for the same repository now.
#[test]
fn another_key_counts_only_after_adding_it_again() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    let stranger = Machine::new();
    stranger.give(&scene.github, "Two");
    let synced = scene.sync().unwrap();
    assert_eq!((synced.new.len(), synced.refused.len()), (0, 1));
    assert_eq!(scene.launcher.titles("apps"), ["One"]);
    // Another repository under the name, by hand.
    let path = store.root().join("github/apps.toml");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        text.replace(
            &scene.machine.key().to_string(),
            &stranger.key().to_string(),
        ),
    )
    .unwrap();
    let listing = store.trusted(&id("apps")).unwrap().releases().unwrap();
    assert_eq!((listing.releases.len(), listing.refused.len()), (0, 1));
}

/// An older Rampe looks only into `sources`, and gives a used name to a build server.
#[test]
fn a_build_server_with_the_name_makes_the_repository_count_for_nothing() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    let other = Machine::new();
    let aside = tempfile::tempdir().unwrap();
    let elsewhere = Store::open(&aside.path().join("store")).unwrap();
    elsewhere.add_source(&server("apps", &other)).unwrap();
    let file = store.root().join("sources/apps.toml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::copy(elsewhere.root().join("sources/apps.toml"), &file).unwrap();

    assert!(matches!(
        store.added(&id("apps")).unwrap(),
        Added::Server(_)
    ));
    let known = store.repositories().unwrap().remove(0);
    assert!(known.problem.unwrap().contains("rampe source rename apps"));
    assert!(!store.still_has_added(&scene.linked.clone().into()));
    // Neither its releases nor its key count under that name.
    let listing = store.trusted(&id("apps")).unwrap().releases().unwrap();
    assert_eq!((listing.releases.len(), listing.refused.len()), (0, 1));
    scene.give("Two");
    assert_eq!(scene.sync().unwrap_err().kind, Kind::NotFound);
    assert_eq!(store.release_refs().unwrap().len(), 1);

    // Whoever means the repository doesn't get the build server.
    for error in [
        store.remove_repository(&id("apps")).unwrap_err(),
        store
            .rename_repository(&id("apps"), &id("games"))
            .unwrap_err(),
    ] {
        assert_eq!(error.kind, Kind::NotFound);
    }
    assert!(store.source(&id("apps")).is_ok());

    // Another name for the build server frees it, and the key decides whose each release is.
    store.rename_added(&id("apps"), &id("lab")).unwrap();
    assert!(store.repositories().unwrap()[0].problem.is_none());
    scene.sync().unwrap();
    assert_eq!(scene.launcher.titles("apps"), ["Two", "One"]);
    assert_eq!(scene.launcher.titles("lab"), Vec::<String>::new());
}

#[test]
fn removing_that_build_server_leaves_the_repository() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    let other = Machine::new();
    let text = format!(
        "url = \"http://127.0.0.1:9\"\nkeys = [\"{}\"]\nreports = true\n",
        other.key()
    );
    fs::create_dir_all(store.root().join("sources")).unwrap();
    fs::write(store.root().join("sources/apps.toml"), text).unwrap();
    store.remove_added(&id("apps")).unwrap();
    assert!(matches!(
        store.added(&id("apps")).unwrap(),
        Added::GitHub(_)
    ));
    scene.sync().unwrap();
    assert_eq!(scene.launcher.titles("apps"), ["One"]);
}

/// A rename is a few steps, and a computer can stop between any two of them.
#[test]
fn a_rename_that_was_interrupted_is_finished() {
    let journal = r#"{"from": "apps", "to": "games"}"#;
    for steps in 0..3 {
        let scene = Scene::new();
        let store = &scene.launcher.store;
        let root = store.root().to_owned();
        scene.give("One");
        scene.sync().unwrap();
        fs::write(root.join("github/rename.json"), journal).unwrap();
        if steps > 0 {
            fs::rename(root.join("releases/apps"), root.join("releases/games")).unwrap();
        }
        if steps > 1 {
            fs::rename(
                root.join("github/apps.toml"),
                root.join("github/games.toml"),
            )
            .unwrap();
        }
        let again = store.rename_added(&id("nobody"), &id("new")).unwrap_err();
        assert_eq!(again.kind, Kind::NotFound);
        scene.give("Two");
        let new = LinkedRepository {
            name: id("games"),
            ..scene.linked.clone()
        };
        if !store.still_has_added(&new.clone().into()) {
            // Whoever locks the store finishes it.
            let _ = store.remove_added(&id("nobody"));
            let _ = store.add_repository(&new);
        }
        follow(&new).next(store).unwrap();
        assert_eq!(
            scene.launcher.titles("games"),
            ["Two", "One"],
            "after {steps} steps"
        );
        assert!(!root.join("github/rename.json").exists());
        assert!(!root.join("github/apps.toml").exists());
        assert_eq!(store.release_refs().unwrap().len(), 2);
    }
}

/// Meanwhile an older Rampe gave one of the names to a build server.
#[test]
fn a_rename_that_was_interrupted_takes_nothing_from_a_build_server() {
    let journal = r#"{"from": "apps", "to": "games"}"#;
    for taken in ["apps", "games"] {
        let scene = Scene::new();
        let store = &scene.launcher.store;
        let root = store.root().to_owned();
        scene.give("One");
        scene.sync().unwrap();
        fs::rename(root.join("releases/apps"), root.join("releases/games")).unwrap();
        fs::write(root.join("github/rename.json"), journal).unwrap();
        let other = Machine::new();
        let text = format!(
            "url = \"http://127.0.0.1:9\"\nkeys = [\"{}\"]\nreports = true\n",
            other.key()
        );
        fs::create_dir_all(root.join("sources")).unwrap();
        fs::write(root.join("sources").join(format!("{taken}.toml")), text).unwrap();
        // Anything that changes the store.
        let _ = store.remove_added(&id("nobody"));
        let _ = store.add_repository(&LinkedRepository {
            name: id("local"),
            ..scene.linked.clone()
        });
        store.add_source(&server("more", &other)).unwrap();
        assert!(!root.join("github/rename.json").exists());

        let taken = id(taken);
        assert!(matches!(store.added(&taken).unwrap(), Added::Server(_)));
        // Nothing that the repository signed counts for the build server.
        let listing = store.trusted(&taken).unwrap().releases().unwrap();
        assert!(listing.releases.is_empty());
        let free = if taken == id("apps") { "games" } else { "apps" };
        let Added::GitHub(now) = store.added(&id(free)).unwrap() else {
            panic!("the repository has the free name");
        };
        follow(&now).next(store).unwrap();
        assert_eq!(scene.launcher.titles(free), ["One"]);
    }
}

#[test]
fn a_file_that_cannot_be_read_switches_off_only_its_own_source() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    let other = Machine::new();
    store.add_source(&server("lab", &other)).unwrap();
    let good = fs::read_to_string(store.root().join("github/apps.toml")).unwrap();
    let write = |name: &str, text: &str| {
        fs::write(store.root().join("github").join(name), text).unwrap();
    };
    let key = scene.machine.key().to_string();
    let bad = [
        String::new(),
        "not toml".into(),
        format!("{good}\ntoken = \"x\"\n"),
        good.replace(&key, "ed25519:00"),
        good.replace(&format!("\"{key}\""), ""),
        good.replace(REPOSITORY, "owner/apps/../.."),
        good.replace("http://127.0.0.1", "http://attacker.example"),
        "x".repeat(2_000_000),
    ];
    for text in bad {
        write("broken.toml", &text);
        assert_ne!(store.added(&id("broken")).unwrap_err().kind, Kind::NotFound);
        let broken = store.repositories().unwrap();
        let broken = broken
            .iter()
            .find(|known| known.name == id("broken"))
            .unwrap();
        assert!(broken.linked.is_none() && broken.problem.is_some());
        assert_eq!(store.all_added().unwrap().len(), 2);
        assert_eq!(scene.launcher.titles("apps"), ["One"]);
        assert!(store.sources().is_ok() && store.all_trusted().is_ok());
        // Its name isn't free, and it can be removed.
        let error = store.add_source(&server("broken", &other)).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        store.remove_added(&id("broken")).unwrap();
        assert!(!store.root().join("github/broken.toml").exists());
    }
}

/// What is only here because of a repository that can't be read counts for nothing.
#[test]
fn releases_of_an_unreadable_repository_are_refused() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    fs::write(store.root().join("github/apps.toml"), "broken").unwrap();
    let listing = store.trusted(&id("apps")).unwrap().releases().unwrap();
    assert_eq!((listing.releases.len(), listing.refused.len()), (0, 1));
    assert!(sync::sync(store, &scene.linked).is_err());
}

#[test]
fn only_a_plain_repository_is_one() {
    for good in ["owner/apps", "A-b/c.d_e", "o_x/-", "o/.github"] {
        assert_eq!(good.parse::<Repository>().unwrap().as_str(), good);
    }
    let long = format!("{}/x", "o".repeat(40));
    let bad = [
        "",
        "/",
        "owner",
        "owner/",
        "/apps",
        "a/b/c",
        "owner/..",
        "owner/.",
        "../apps",
        "owner/apps?x",
        "owner/apps#x",
        "owner/a%2Fb",
        "owner/a b",
        "ownér/apps",
        "owner/apps.git",
        "https://github.com/owner/apps",
        "owner/apps\n",
        "o.w/apps",
        &long,
    ];
    for bad in bad {
        let error = bad.parse::<Repository>().unwrap_err();
        assert_eq!(error.kind, Kind::Invalid, "{bad}");
    }
    let name = |text: &str| text.parse::<Repository>().unwrap().suggested_name();
    assert_eq!(name("Owner/My_Apps.New"), Some(id("my-apps-new")));
    assert_eq!(name("owner/-"), None);
}

/// Everything that is asked has only names from this computer in it.
#[test]
fn addresses_from_answers_are_not_used() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    let plain = |asked: &Asked| {
        let list = asked.path.starts_with("/repos/owner/apps/releases");
        list || asked.to_storage && asked.path.starts_with("/file/")
    };
    assert!(scene.github.asked().iter().all(plain));
    let _: &Path = scene.launcher.store.root();
}

/// The list says it once, and answers after that with nothing new.
#[test]
fn a_listed_release_that_is_not_there_yet_is_asked_for_again() {
    let scene = Scene::new();
    let one = scene.give("One");
    let store = &scene.launcher.store;
    let mut follow = scene.follow();
    // So that this fails and doesn't wait for ever, should nobody ask again.
    std::thread::spawn({
        let store = store.clone();
        move || {
            std::thread::sleep(Duration::from_secs(10));
            let _ = store.remove_added(&id("apps"));
        }
    });
    for file in ["release.json", "release.sig"] {
        breaks(&scene, &one, file, 404);
        let synced = follow.next(store).unwrap();
        assert_eq!(synced.unfinished, Some(Unfinished::Missing), "{file}");
        assert!(synced.new.is_empty() && synced.refused.is_empty());
    }
    scene.github.be_honest();
    let synced = follow.next(store).unwrap();
    assert_eq!((synced.new.len(), synced.unfinished), (1, None));
}

/// Makes GitHub answer with this status when it is asked for a file of this release.
fn breaks(scene: &Scene, release: &Release, file: &str, status: u16) {
    let tag = tag_of(release);
    let mut broken = None;
    scene.github.change(|releases| {
        let mut releases = releases.iter_mut();
        let listed = releases.find(|listed| listed.tag == tag).unwrap();
        broken = Some(format!("/assets/{}", listed.asset(file).id));
    });
    let broken = broken.unwrap();
    scene.github.lie(move |asked| {
        let is_it = !asked.to_storage && asked.path.ends_with(&broken);
        is_it.then(|| Answer::new(status))
    });
}

#[test]
fn a_broken_release_does_not_keep_the_others_away() {
    let scene = Scene::new();
    let [one, two, three] = ["One", "Two", "Three"].map(|title| scene.give(title));
    let store = &scene.launcher.store;
    for release in [&one, &two, &three] {
        breaks(&scene, release, "release.json", 500);
        let mut follow = scene.follow();
        let error = follow.next(store).unwrap_err();
        assert_eq!(error.kind, Kind::Unreachable);
        assert!(error.message.contains("learned all the same: 2"), "{error}");
        let title = &release.record().title;
        let known = scene.launcher.titles("apps");
        assert!(known.len() == 2 && !known.contains(title), "{known:?}");
        // Only that one is left.
        scene.github.asked();
        let error = follow.next(store).unwrap_err();
        assert!(!error.message.contains("all the same"), "{error}");
        assert_eq!(scene.github.asked().len(), 2);
        scene.github.be_honest();
        assert_eq!(follow.next(store).unwrap().new.len(), 1);
        store.remove_added(&id("apps")).unwrap();
        store.add_repository(&scene.linked).unwrap();
    }

    // If nothing works, it isn't about the releases.
    for title in ["Four", "Five", "Six"] {
        scene.give(title);
    }
    scene
        .github
        .lie(|asked| asked.path.contains("/assets/").then(|| Answer::new(500)));
    scene.github.asked();
    assert_eq!(scene.sync().unwrap_err().kind, Kind::Unreachable);
    assert_eq!(scene.github.asked().len(), 4);
}

/// GitHub's documentation asks for longer and longer breaks.
#[test]
fn each_refusal_in_a_row_makes_the_rest_longer() {
    let scene = Scene::new();
    let least_rest = Duration::from_secs(1);
    let mut follow = Follow::at_pace(
        scene.linked.clone(),
        Pace {
            least_rest,
            ..pace()
        },
    );
    scene.github.lie(|_| Some(limited(429, &[])));
    let mut rests = |expected: f64| {
        let synced = follow.next(&scene.launcher.store).unwrap();
        let Some(Unfinished::AskedTooOften { until }) = synced.unfinished else {
            panic!("{synced:?}");
        };
        let rest = until.duration_since(Timestamp::now()).as_secs_f64();
        assert!((expected - 0.5..=expected).contains(&rest), "{rest}");
    };
    rests(1.0);
    rests(2.0);
}

/// Without the list a release is asked for by its tag. What comes back can be another one.
#[test]
fn an_answer_about_another_release_is_refused_as_that() {
    let scene = Scene::new();
    let [one, two] = ["One", "Two"].map(|title| scene.give(title));
    scene.sync().unwrap();
    let github = scene.github.clone();
    let (asked_tag, other) = (one.record().release.clone(), tag_of(&two));
    scene.github.lie(move |asked| {
        let is_it = asked.path.contains("/tags/") && asked.path.ends_with(asked_tag.as_str());
        let path = format!("/repos/{REPOSITORY}/releases/tags/{other}");
        is_it.then(|| {
            github.honest(&Asked {
                path,
                ..asked.clone()
            })
        })
    });
    scene.github.asked();
    let error = scene.download(&one).unwrap_err();
    assert_eq!(error.kind, Kind::Refused);
    assert!(error.message.contains("another release"), "{error}");
    // None of its files was asked for.
    assert_eq!(scene.github.asked().len(), 1);
}

/// What somebody removed isn't offered again. Only the whole list can end that.
#[test]
fn what_was_removed_here_is_not_forgotten_too_early() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let store = &scene.launcher.store;
    let one = ReleaseRef::from(&scene.known(&one));
    store.remove(&one).unwrap();
    assert!(store.was_removed(&one));
    pages(&scene.github, |_| (json!([]), true));
    let synced = scene.sync().unwrap();
    assert_eq!(synced.unfinished, Some(Unfinished::TooMany));
    assert!(store.was_removed(&one));
    pages(&scene.github, |_| (json!([]), false));
    scene.sync().unwrap();
    assert!(!store.was_removed(&one));
}

#[test]
fn removing_the_files_asks_nobody_and_keeps_the_offer() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);
    let store = &scene.launcher.store;
    let name = ReleaseRef::from(&scene.known(&one));
    store.set_pinned(&name, true).unwrap();
    assert_eq!(store.remove_files(&name).unwrap_err().kind, Kind::Busy);
    assert_eq!(scene.states(), [State::Ready]);
    store.set_pinned(&name, false).unwrap();
    scene.github.asked();
    when_free(|| store.remove_files(&name));
    assert!(scene.github.asked().is_empty());
    assert_eq!(scene.states(), [State::Available]);
    assert!(store.was_removed(&name));
    // It is still the repository's.
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);

    // That the files are gone there stays known.
    scene
        .github
        .change(|releases| releases[0].assets.retain(|a| a.name.contains("release")));
    scene.sync().unwrap();
    when_free(|| store.remove_files(&name));
    assert_eq!(scene.states(), [State::Expired]);

    // What was published here has nobody who offers it.
    let own = Machine::new();
    let release = ReleaseRef::from(&own.publish("demo", "Mine"));
    own.store.remove_files(&release).unwrap();
    assert!(own.store.release_refs().unwrap().is_empty());
}

/// Gives the name of the repository to a build server, as an older Rampe does. It has the same key:
/// one computer that serves its releases and exports them has only one.
fn take_name(scene: &Scene) {
    let sources = scene.launcher.store.root().join("sources");
    fs::create_dir_all(&sources).unwrap();
    let text = format!(
        "url = \"http://127.0.0.1:9\"\nkeys = [\"{}\"]\nreports = true\n",
        scene.machine.key()
    );
    fs::write(sources.join("apps.toml"), text).unwrap();
}

fn origin(store: &Store, release: &Release) -> PathBuf {
    let record = release.record();
    let dir = store
        .root()
        .join("releases/apps")
        .join(record.app.id.as_str());
    dir.join(record.release.as_str()).join("repository")
}

/// Why nothing under this name counts.
#[track_caller]
fn refusal(store: &Store, name: &str) -> String {
    let mut listing = store.trusted(&id(name)).unwrap().releases().unwrap();
    assert_eq!((listing.releases.len(), listing.refused.len()), (0, 1));
    listing.refused.remove(0).reason
}

#[test]
fn a_release_from_the_repository_is_never_one_of_a_build_server_with_its_key() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    let known = scene.known(&one);
    let file = origin(store, &one);
    assert_eq!(fs::read_to_string(&file).unwrap(), "owner/apps\n");

    take_name(&scene);
    let reason = refusal(store, "apps");
    assert!(
        reason.contains("owner/apps on GitHub") && reason.contains("a build server now"),
        "{reason}"
    );
    // Also not for somebody who has read either of them before.
    let download = |source| {
        let result = store.download(&source, &known, &Target::current(), &mut |_| {
            ControlFlow::Continue(())
        });
        result.unwrap_err()
    };
    let error = download(store.trusted(&id("apps")).unwrap());
    assert_eq!(error.kind, Kind::Invalid, "{error}");
    let error = download(
        scene
            .linked
            .online_with(&scene.launcher.store, pace().patience),
    );
    assert_eq!(error.kind, Kind::NotFound, "{error}");
    assert!(file.exists());

    // The other way round, and what can't be read is nobody's.
    fs::remove_file(store.root().join("sources/apps.toml")).unwrap();
    assert_eq!(scene.states(), [State::Available]);
    for (text, says) in [
        (None, "it came from a build server"),
        (Some("owner/other"), "owner/other on GitHub"),
        (Some("owner/apps/x"), "repository: "),
        (Some(""), "repository: "),
    ] {
        match text {
            None => fs::remove_file(&file).unwrap(),
            Some(text) => fs::write(&file, text).unwrap(),
        }
        let reason = refusal(store, "apps");
        assert!(reason.contains(says), "{text:?}: {reason}");
        // The repository has it, so now it is from there.
        assert_eq!(scene.sync().unwrap().new.len(), 1);
        assert_eq!(scene.states(), [State::Available]);
    }
}

/// A run of the release, and nobody has touched what is written about it.
fn run_of(scene: &Scene, release: &Release) -> run::RunRecord {
    let store = &scene.launcher.store;
    scene.download(release).unwrap();
    let source = store.trusted(&id("apps")).unwrap();
    let build = store.prepare(&source, &scene.known(release), &Target::current());
    let running = run::start(store, build.unwrap(), run::Request::default(), None).unwrap();
    running.wait(&AtomicBool::new(false)).unwrap()
}

/// Changes `run.json` by hand.
fn rewrite(store: &Store, run: &Id, change: impl FnOnce(&mut Value)) {
    let path = store
        .root()
        .join("runs")
        .join(run.as_str())
        .join("run.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut record);
    fs::write(&path, record.to_string()).unwrap();
}

/// What an older Rampe leaves of `run.json` when it writes a note. Then the report waits.
fn forget_repository(record: &mut Value) {
    record.as_object_mut().unwrap().remove("repository");
    record["report"] = json!({"state": "unsent"});
}

#[test]
fn a_build_server_with_the_key_of_the_repository_gets_no_report() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    let run = run_of(&scene, &one);
    // Another one is about to start when the name is taken.
    let source = store.trusted(&id("apps")).unwrap();
    let build = store.prepare(&source, &scene.known(&one), &Target::current());
    let build = build.unwrap();
    take_name(&scene);
    let running = run::start(store, build, run::Request::default(), None).unwrap();
    assert_eq!(running.record().report, Sending::Off);
    let later = running.wait(&AtomicBool::new(false)).unwrap();

    for run in [&run, &later] {
        assert!(!store.wants_reports(run));
        // It says that it waits, and still doesn't go.
        rewrite(store, &run.run, |record| {
            record["report"] = json!({"state": "unsent"});
        });
        assert_eq!(store.run(run.run.as_str()).unwrap().report, Sending::Off);
        rewrite(store, &run.run, forget_repository);
        let read = store.run(run.run.as_str()).unwrap();
        assert_eq!(
            (&read.repository, &read.report),
            (&run.repository, &Sending::Off)
        );
        let error = store.send_report(&run.run).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid, "{error}");
        assert!(error.message.contains("owner/apps"), "{error}");
    }
    let effort = rampe_core::report::Effort::TooOldToo;
    assert!(store.send_all(&id("apps"), effort).unwrap().is_empty());

    // What can't be read doesn't pass for a build server's.
    let dir = store.root().join("runs").join(run.run.as_str());
    fs::write(dir.join("repository"), "?").unwrap();
    assert_eq!(store.send_report(&run.run).unwrap_err().kind, Kind::Refused);
}

/// A run from a build server that is gone, and a repository has its name now.
#[test]
fn a_repository_gets_no_report_under_any_name() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    let run = run_of(&scene, &one).run;
    let dir = store.root().join("runs").join(run.as_str());
    fs::remove_file(dir.join("repository")).unwrap();
    rewrite(store, &run, forget_repository);
    let error = store.send_report(&run).unwrap_err();
    assert_eq!(error.kind, Kind::Invalid, "{error}");
    assert!(error.message.contains("is a repository"), "{error}");
}

#[test]
fn a_rename_takes_only_the_runs_of_its_own_kind_along() {
    for server_moves in [true, false] {
        let scene = Scene::new();
        let store = &scene.launcher.store;
        let one = scene.give("One");
        scene.sync().unwrap();
        // One as it should be, one that an older Rampe has changed, one of a build server.
        let [good, changed, theirs] = [(); 3].map(|()| run_of(&scene, &one).run);
        rewrite(store, &changed, forget_repository);
        rewrite(store, &theirs, forget_repository);
        let dir = store.root().join("runs").join(theirs.as_str());
        fs::remove_file(dir.join("repository")).unwrap();
        if server_moves {
            take_name(&scene);
        }
        when_free(|| store.rename_added(&id("apps"), &id("moved")));
        let name = |run: &Id| store.run(run.as_str()).unwrap().release.source;
        let [ours, other] = match server_moves {
            true => ["apps", "moved"],
            false => ["moved", "apps"],
        };
        assert_eq!(
            [name(&good), name(&changed), name(&theirs)],
            [id(ours), id(ours), id(other)],
            "{server_moves}"
        );
        if server_moves {
            assert!(refusal(store, "moved").contains("owner/apps on GitHub"));
        }
    }
}

/// Whatever a sender says about it: the release was published here.
#[test]
fn a_received_report_is_about_no_repository() {
    let scene = Scene::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let mut run = run_of(&scene, &one);
    run.files.clear();
    assert!(run.repository.is_some());
    let head = json!({"log": 0, "run": serde_json::to_value(&run).unwrap()});
    let body = format!("{head}\n");
    let there = &scene.machine.store;
    let kept = there
        .receive_report(
            &ReleaseRef::from(&one),
            &run.run,
            None,
            body.len() as u64,
            body.as_bytes(),
        )
        .unwrap();
    assert_eq!(kept.run.repository, None);
    assert_eq!(there.run(run.run.as_str()).unwrap().repository, None);
}

/// Until it is finished nobody knows which names are free.
#[test]
fn a_rename_that_cannot_be_finished_stops_every_new_name() {
    for journal in ["github/rename.json", "rename.json"] {
        let scene = Scene::new();
        let store = &scene.launcher.store;
        let other = Machine::new();
        store.add_source(&server("lab", &other)).unwrap();
        fs::create_dir(store.root().join(journal)).unwrap();
        let new = LinkedRepository {
            name: id("new"),
            ..scene.linked.clone()
        };
        let results = [
            store.add_source(&server("new", &other)),
            store.add_repository(&new),
            store.rename_added(&id("lab"), &id("new")).map(|_| ()),
            store.rename_added(&id("apps"), &id("new")).map(|_| ()),
        ];
        for result in results {
            assert_eq!(result.unwrap_err().kind, Kind::Io, "{journal}");
        }
        let names: Vec<_> = store.all_added().unwrap();
        let names: Vec<_> = names.iter().map(|a| a.name().to_string()).collect();
        assert_eq!(names, ["apps", "lab"]);
    }
}

/// GitHub counts each question by the hour, so one that stays missing can't cost one each time.
#[test]
fn a_release_that_stays_missing_is_left_alone_for_a_while() {
    let scene = Scene::new();
    let one = scene.give("One");
    breaks(&scene, &one, "release.json", 404);
    let store = &scene.launcher.store;
    let missing_rest = Duration::from_secs(3600);
    let mut follow = Follow::at_pace(
        scene.linked.clone(),
        Pace {
            missing_rest,
            ..pace()
        },
    );
    let for_files = || {
        let asked = scene.github.asked().into_iter();
        asked.filter(|a| a.path.contains("/assets/")).count()
    };
    scene.github.asked();
    assert_eq!(
        follow.next(store).unwrap().unfinished,
        Some(Unfinished::Missing)
    );
    assert_eq!(for_files(), 1);
    for _ in 0..3 {
        let synced = follow.next(store).unwrap();
        assert_eq!(synced.unfinished, Some(Unfinished::Missing));
        assert_eq!(for_files(), 0);
    }
    // It keeps no other one away.
    scene.give("Two");
    assert_eq!(follow.next(store).unwrap().new.len(), 1);
    assert_eq!(scene.launcher.titles("apps"), ["Two"]);
    for_files();

    // Whoever asks now gets an answer now.
    assert_eq!(scene.sync().unwrap().unfinished, Some(Unfinished::Missing));
    assert_eq!(for_files(), 1);
    scene.github.be_honest();
    assert_eq!(
        follow.next(store).unwrap().unfinished,
        Some(Unfinished::Missing)
    );
    assert_eq!(sync::sync(store, &scene.linked).unwrap().new.len(), 1);
    // And the one that waited hears that nothing is missing any more.
    let synced = follow.next(store).unwrap();
    assert_eq!((synced.new.len(), synced.unfinished), (0, None));
}

// Private repositories

const TOKEN: &str = "github_pat_TEST_b51c7e0d";

fn token(text: &str) -> Token {
    Token::read(text.as_bytes()).unwrap()
}

/// A private repository, and a launcher that has its token. At the end of each test every question
/// is looked at: the token went to the API, and nowhere else.
struct Private(Scene);

impl std::ops::Deref for Private {
    type Target = Scene;
    fn deref(&self) -> &Scene {
        &self.0
    }
}

impl Drop for Private {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.github.check_token(TOKEN);
        }
    }
}

impl Private {
    fn new() -> Self {
        let scene = Private::without_token();
        scene.set(TOKEN);
        scene
    }

    fn without_token() -> Self {
        let scene = Scene::new();
        scene.github.hide(TOKEN);
        Private(scene)
    }

    fn set(&self, text: &str) {
        let store = &self.launcher.store;
        store.set_token(&self.linked, &token(text)).unwrap();
    }

    fn file(&self, name: &str) -> PathBuf {
        self.launcher.store.root().join("tokens").join(name)
    }

    /// As it is written for a source of this repository.
    fn text(&self) -> String {
        format!("{}\n{REPOSITORY}\n{TOKEN}\n", self.github.url())
    }

    /// Follows the source without waiting for an hour if it should be there at once: the source
    /// goes before that, which ends it.
    fn soon<T>(&self, follows: impl FnOnce() -> T) -> T {
        let (done, is_done) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if is_done.recv_timeout(Duration::from_secs(20)).is_err() {
                    let _ = self.launcher.store.remove_added(&id("apps"));
                }
            });
            let result = follows();
            let _ = done.send(());
            result
        })
    }

    /// Fails to sync, without a word about the token.
    #[track_caller]
    fn fails(&self) -> String {
        let error = self.sync().unwrap_err();
        assert_eq!(error.kind, Kind::Unreachable, "{error}");
        assert!(!format!("{error:?}").contains(TOKEN), "{error:?}");
        error.message
    }
}

#[test]
fn a_private_repository_is_read_with_its_token() {
    let scene = Private::without_token();
    let one = scene.give("One");
    assert!(scene.fails().contains("rampe source token apps"));
    assert_eq!(scene.github.check_token(TOKEN), 0);
    assert!(scene.launcher.store.token_state(&scene.linked).is_none());

    let before = Timestamp::now().as_second();
    scene.set(TOKEN);
    let state = scene.launcher.store.token_state(&scene.linked).unwrap();
    assert!(state.problem.is_none() && state.set.unwrap().as_second() >= before);
    scene.github.asked();
    assert_eq!(scene.sync().unwrap().new.len(), 1);
    scene.download(&one).unwrap();
    assert_eq!(scene.states(), [State::Ready]);
    let asked = scene.github.asked();
    let (storage, api): (Vec<_>, Vec<_>) = asked.into_iter().partition(|a| a.to_storage);
    assert_eq!(storage.len(), 3);
    // Each of them, and only these.
    assert_eq!(scene.github.check_token(TOKEN), api.len());

    // Taken away it counts no more, also for whoever had asked with it.
    let source = scene
        .linked
        .online_with(&scene.launcher.store, pace().patience);
    let release = &one.record().release;
    source.release(&id("demo"), release).unwrap();
    assert!(scene.launcher.store.remove_token(&id("apps")).unwrap());
    assert!(!scene.launcher.store.remove_token(&id("apps")).unwrap());
    let had_it = scene.github.check_token(TOKEN);
    assert_eq!(
        source.release(&id("demo"), release).unwrap_err().kind,
        Kind::Unreachable
    );
    assert_eq!(scene.github.check_token(TOKEN), had_it);
}

#[test]
fn a_token_is_a_file_that_nobody_else_can_read() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let scene = Private::without_token();
    let one = scene.give("One");
    let (file, dir) = (scene.file("apps"), scene.file(""));
    // Also if the directory came from elsewhere.
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    scene.set("another");
    // Never into a file that is there: somebody could have that open, or it could lead elsewhere.
    let (open, kept) = (0o666, scene.launcher.store.root().join("kept"));
    fs::set_permissions(&file, fs::Permissions::from_mode(open)).unwrap();
    fs::hard_link(&file, &kept).unwrap();
    scene.set(TOKEN);
    assert!(!fs::read_to_string(&kept).unwrap().contains(TOKEN));
    assert_eq!((mode(&file), mode(&dir)), (0o600, 0o700));
    assert_eq!(fs::read_to_string(&file).unwrap(), scene.text());
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    scene.sync().unwrap();

    // Part of a download stays, because nothing is wrong with that.
    let hash = sha(&one);
    let partial = scene.launcher.store.root().join("partial");
    fs::create_dir_all(&partial).unwrap();
    let bytes = fs::read(scene.machine.export(&one).join(&hash)).unwrap();
    fs::write(partial.join(&hash), &bytes[..40]).unwrap();
    for open in [0o640, 0o604, 0o620, 0o602, 0o610, 0o601] {
        fs::set_permissions(&file, fs::Permissions::from_mode(open)).unwrap();
        scene.github.asked();
        let message = scene.fails();
        assert!(message.contains("chmod 600"), "{message}");
        let error = scene.download(&one).unwrap_err();
        assert_eq!(error.kind, Kind::Unreachable);
        assert!(error.message.contains("chmod 600"), "{error}");
        assert!(scene.github.asked().is_empty(), "{open:o}");
        let state = scene.launcher.store.token_state(&scene.linked).unwrap();
        assert!(state.problem.unwrap().contains("chmod 600"));
    }
    assert_eq!(fs::read(partial.join(&hash)).unwrap(), &bytes[..40]);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    scene.download(&one).unwrap();
}

/// None of these is sent, and nothing is asked without it either.
#[test]
fn a_token_for_something_else_is_not_sent() {
    let scene = Private::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let (url, good) = (scene.github.url(), scene.text());
    let bad = [
        good.replace(&url, "https://api.github.com"),
        good.replace(&url, "http://127.0.0.1:9"),
        good.replace(&url, &format!("{url}/")),
        good.replace(REPOSITORY, "owner/other"),
        good.replace(REPOSITORY, ""),
        String::new(),
        TOKEN.into(),
        good.replace(TOKEN, ""),
        good.replace(TOKEN, &format!("{TOKEN} {TOKEN}")),
        // A later version could limit it like that.
        format!("{good}until 2027-01-01\n"),
        format!("{good}\nuntil 2027-01-01\n"),
        format!("{good}{}", "\n".repeat(10_000)),
    ];
    for text in bad {
        fs::write(scene.file("apps"), &text).unwrap();
        scene.github.asked();
        let error = scene.sync().unwrap_err();
        assert!(error.about_token().is_some());
        let message = scene.fails();
        assert!(message.contains("it wasn't asked"), "{message}");
        let message = scene.refuses_download(&one, Kind::Unreachable);
        assert!(!message.contains(TOKEN), "{message}");
        assert!(scene.github.asked().is_empty(), "{text:.200}");
        let state = scene.launcher.store.token_state(&scene.linked).unwrap();
        assert!(!format!("{state:?}").contains(TOKEN));
        assert!(state.problem.is_some());
    }
    // One that is there and can't be read isn't none. It says nothing about the token, and is tried
    // again as soon as any other error.
    let is_of_the_disk = || {
        scene.github.asked();
        let mut follow = scene.follow();
        for _ in 0..2 {
            let error = scene.soon(|| follow.next(&scene.launcher.store));
            let error = error.unwrap_err();
            assert_eq!(error.kind, Kind::Unreachable);
            assert!(error.about_token().is_none(), "{error}");
            assert!(error.message.contains("it wasn't asked"), "{error}");
            assert!(error.message.contains("tokens/apps"), "{error}");
        }
        assert!(scene.github.asked().is_empty());
    };
    fs::remove_file(scene.file("apps")).unwrap();
    std::os::unix::fs::symlink("nowhere", scene.file("apps")).unwrap();
    is_of_the_disk();
    fs::remove_file(scene.file("apps")).unwrap();
    fs::remove_dir(scene.file("")).unwrap();
    let dir = scene.launcher.store.root().join("tokens");
    fs::write(&dir, "").unwrap();
    is_of_the_disk();
    fs::remove_file(dir).unwrap();
    scene.set(TOKEN);
    scene.download(&one).unwrap();

    // Everybody on the way could read it there, so such a source is none, whatever its token says.
    let source = scene.launcher.store.root().join("github/apps.toml");
    let honest = fs::read_to_string(&source).unwrap();
    let plain = "http://api.example.com";
    fs::write(&source, honest.replace(&url, plain)).unwrap();
    fs::write(scene.file("apps"), good.replace(&url, plain)).unwrap();
    let error = scene.launcher.store.added(&id("apps")).unwrap_err();
    assert_eq!(error.kind, Kind::Invalid, "{error}");
}

/// GitHub locks a person out for a while who comes with wrong tokens again and again.
#[test]
fn a_token_that_does_not_work_is_not_tried_again() {
    let blocked = r#"{"message": "Resource not accessible by personal access token"}"#;
    let cases = [
        (Answer::new(401), "has expired"),
        (Answer::new(403).body(blocked), "isn't allowed"),
        (Answer::new(404), "or the token isn't allowed"),
    ];
    assert_eq!(Pace::default().login_rest, Duration::from_secs(60 * 60));
    for (bad, words) in cases {
        let answer = bad.clone();
        let scene = Private::new();
        scene.give("One");
        let store = &scene.launcher.store;
        scene.github.lie(move |_| Some(answer.clone()));
        scene.github.asked();
        let message = scene.fails();
        assert!(message.contains(words), "{message}");
        assert!(message.contains("rampe source token apps"), "{message}");
        assert_eq!(scene.github.asked().len(), 1);

        // Only after a long time, which is short here once.
        for login_rest in [pace().login_rest, Duration::from_millis(300)] {
            let mut follow = Follow::at_pace(
                scene.linked.clone(),
                Pace {
                    login_rest,
                    ..pace()
                },
            );
            let first = follow.next(store).unwrap_err();
            scene.github.asked();
            let asks_again = login_rest < Duration::from_secs(1);
            std::thread::scope(|scope| {
                let changing = scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(1500));
                    let asked = scene.github.asked().len();
                    scene.github.be_honest();
                    scene.set(TOKEN);
                    asked
                });
                let start = Instant::now();
                let result = scene.soon(|| {
                    let mut result = follow.next(store);
                    while asks_again && let Err(error) = &result {
                        // It is still the same one.
                        assert_eq!(error.about_token(), first.about_token());
                        result = follow.next(store);
                    }
                    result
                });
                // At once when there is another one.
                let new = result.unwrap().new.len();
                assert!(start.elapsed() < Duration::from_secs(5));
                assert_eq!(changing.join().unwrap() > 0, asks_again, "{words}");
                assert!(new <= 1);
            });
            let refused = scene.launcher.titles("apps");
            assert_eq!(refused, ["One"]);
            let answer = bad.clone();
            scene.github.lie(move |_| Some(answer.clone()));
            // Another one that doesn't work either is news.
            scene.set(TOKEN);
            let another = scene.soon(|| follow.next(store)).unwrap_err();
            assert_ne!(another.about_token(), first.about_token());
        }
    }
}

/// It ends the look at once: it is the same for every other release, and says nothing about any.
#[test]
fn a_token_that_ends_in_between_is_no_fault_of_a_release() {
    for status in [401, 403] {
        let scene = Private::new();
        for title in ["One", "Two", "Three", "Four"] {
            scene.give(title);
        }
        let store = &scene.launcher.store;
        let mut follow = scene.follow();
        scene.github.lie(move |asked| {
            let is_file = !asked.to_storage && asked.path.contains("/assets/");
            is_file.then(|| Answer::new(status))
        });
        let error = scene.soon(|| follow.next(store)).unwrap_err();
        assert!(error.about_token().is_some(), "{error}");
        assert_eq!(scene.github.asked().len(), 2);
        // The same if it is the file of the token that changes meanwhile.
        let file = scene.file("apps");
        scene.github.lie(move |asked| {
            let is_file = !asked.to_storage && asked.path.contains("/assets/");
            is_file.then(|| {
                fs::write(&file, "broken").unwrap();
                Answer::new(500)
            })
        });
        scene.set(TOKEN);
        let error = scene.soon(|| follow.next(store)).unwrap_err();
        assert!(!error.message.contains("refused"), "{error}");
        assert_eq!(scene.github.asked().len(), 2);

        scene.github.be_honest();
        scene.set(TOKEN);
        let synced = scene.soon(|| follow.next(store)).unwrap();
        assert_eq!((synced.new.len(), synced.refused.len()), (4, 0));
    }
}

#[test]
fn a_limit_is_still_a_limit_with_a_token() {
    let scene = Private::new();
    scene.give("One");
    for (status, headers) in [
        (403, vec![("x-ratelimit-remaining", "0".to_owned())]),
        (403, vec![("retry-after", "60".to_owned())]),
        (403, vec![]),
        (429, vec![]),
    ] {
        let answer = limited(status, &headers);
        scene.github.lie(move |_| Some(answer.clone()));
        let unfinished = scene.sync().unwrap().unfinished;
        assert!(
            matches!(unfinished, Some(Unfinished::AskedTooOften { .. })),
            "{status} {headers:?}: {unfinished:?}"
        );
    }
}

/// With a token GitHub doesn't count the question if nothing changed. So each look is at all of the
/// list, and what goes shows at once.
#[test]
fn with_a_token_each_look_is_at_the_whole_list() {
    let scene = Private::new();
    scene.give("One");
    for n in 0..100 {
        scene.github.publish(&format!("v{n}"), Vec::new());
    }
    let store = &scene.launcher.store;
    let mut follow = scene.follow();
    assert_eq!(follow.next(store).unwrap().new.len(), 1);
    // The first page stays as it is.
    scene.github.lie({
        let github = scene.github.clone();
        move |asked| {
            let first = asked.path.ends_with("page=1");
            first.then(|| Answer {
                status: 304,
                ..github.honest(asked).body("")
            })
        }
    });
    scene.github.change(|releases| {
        releases.pop();
    });
    scene.github.asked();
    scene.soon(|| follow.next(store)).unwrap();
    assert!(store.release_refs().unwrap().is_empty());
    for asked in scene.github.asked() {
        assert!(asked.headers.contains_key("if-none-match"), "{asked:?}");
    }
}

/// Whoever can write to a repository also gets releases that aren't published yet, and those don't
/// have all of their files.
#[test]
fn a_draft_is_no_release() {
    let scene = Private::new();
    let one = scene.give("One");
    let github = scene.github.clone();
    scene.github.lie(move |asked| {
        let mut honest = github.honest(asked);
        if honest.status == 200 && asked.path.contains("page=1") {
            let mut list: Vec<Value> = serde_json::from_slice(&honest.body).unwrap();
            let mut draft = list[0].clone();
            draft["draft"] = json!(true);
            draft["assets"] = json!([]);
            // Also one for a release that is there.
            list.insert(0, draft.clone());
            draft["tag_name"] = json!("rampe/demo/20270101-000000-abcdef");
            list.insert(0, draft);
            honest = Answer::json(&list.into());
        }
        Some(honest)
    });
    let synced = scene.sync().unwrap();
    assert_eq!((synced.new.len(), synced.refused.len()), (1, 0));
    assert_eq!(synced.unfinished, None);
    scene.download(&one).unwrap();
}

/// Neither the API nor the storage can send it anywhere else.
#[test]
fn a_redirect_takes_no_token_along() {
    let scene = Private::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let elsewhere = GitHub::start();
    let to = [
        format!("{}/repos/{REPOSITORY}/releases", elsewhere.url()),
        format!("http://{}/file/1", scene.github.storage),
        format!("{}/repos/{REPOSITORY}/releases/2", scene.github.url()),
    ];
    for status in [301, 302, 303, 307, 308] {
        for to in to.clone() {
            // The list, and nothing after it.
            let location = to.clone();
            scene
                .github
                .lie(move |_| Some(Answer::new(status).header("Location", &location)));
            scene.github.asked();
            scene.fails();
            assert_eq!(scene.github.asked().len(), 1);
            // The storage.
            scene.github.lie(move |asked| {
                let answer = Answer::new(status).header("Location", &to);
                asked.to_storage.then_some(answer)
            });
            scene.refuses_download(&one, Kind::Unreachable);
        }
    }
    assert!(elsewhere.asked().is_empty());
    // A file elsewhere is asked for there, with nothing that says who asks.
    let other = format!("{}/file", elsewhere.url());
    scene.github.lie(move |asked| {
        asked
            .path
            .contains("/assets/")
            .then(|| Answer::redirect(&other))
    });
    assert!(scene.download(&one).is_err());
    assert_eq!(elsewhere.asked().len(), 1);
    assert_eq!(elsewhere.check_token(TOKEN), 0);
}

/// What GitHub answers never shows a token, even if it has it in it, whichever question it is to.
#[test]
fn an_answer_that_repeats_the_token_shows_it_to_nobody() {
    let scene = Private::new();
    let one = scene.give("One");
    scene.sync().unwrap();
    let asset = |id| json!({"id": id, "name": TOKEN, "size": 1});
    let tag = "rampe/demo/20270101-000000-abcdef";
    // Nobody is there, and somebody who knows no TLS.
    let nobody = format!("https://127.0.0.1:1/{TOKEN}");
    let plain = format!("https://{}/{TOKEN}", scene.github.storage);
    let answers = [
        Answer::new(401).body(TOKEN),
        Answer::new(403).body(format!("{{\"message\": \"{TOKEN}\"}}")),
        Answer::new(404).body(TOKEN),
        Answer::new(429).body(format!("rate limit {TOKEN}")),
        Answer::new(500).body(TOKEN),
        Answer::new(302).header("Location", nobody),
        Answer::new(302).header("Location", plain),
        Answer::new(302).header("Location", format!("https://{TOKEN}@127.0.0.1/")),
        Answer::new(302).header("Location", format!("ftp://{TOKEN}")),
        Answer::new(200).body(TOKEN),
        Answer::json(&json!(TOKEN)),
        Answer::json(&json!([TOKEN])),
        Answer::json(&json!({"tag_name": TOKEN, "assets": []})),
        Answer::json(&json!([{"tag_name": tag, "assets": TOKEN}])),
        Answer::json(&json!([{"tag_name": tag, "assets": [{"id": TOKEN}]}])),
        Answer::json(&json!([{"tag_name": tag, "assets": [asset(1), asset(2)]}])),
        Answer::json(&json!([{"tag_name": format!("rampe/demo/{TOKEN}"), "assets": []}])),
        Answer::new(200).header(TOKEN, TOKEN).header("Link", TOKEN),
        Answer::new(200).header("Transfer-Encoding", TOKEN),
        Answer::new(206).header("Content-Range", TOKEN),
    ];
    let mut assets = Vec::new();
    scene.change(|listed| assets = listed.assets.iter().map(|asset| asset.id).collect());
    assert_eq!(assets.len(), 3);
    let files = assets.iter();
    let places = files.flat_map(|id| [format!("/assets/{id}"), format!("/file/{id}")]);
    let mut places: Vec<String> = places.collect();
    places.extend(["?per_page=".into(), "/tags/".into()]);
    let store = &scene.launcher.store;
    let all = || {
        let source = scene.linked.online_with(store, pace().patience);
        let release = source.release(&id("demo"), &one.record().release);
        // The list goes last. It can say that the release is gone.
        format!("{release:?} {:?} {:?}", scene.download(&one), scene.sync())
    };
    for place in places {
        for answer in answers.clone() {
            let what = format!("{place}: {answer:?}");
            let lied = std::sync::Arc::new(AtomicBool::new(false));
            let (here, has_lied) = (place.clone(), lied.clone());
            scene.github.lie(move |asked| {
                let is_it = match here.starts_with('?') {
                    true => asked.path.contains(&here),
                    false => asked.path.contains(&here) || asked.path.ends_with(&here),
                };
                has_lied.fetch_or(is_it, std::sync::atomic::Ordering::Relaxed);
                is_it.then(|| answer.clone())
            });
            let said = all();
            assert!(!said.contains(TOKEN), "{what}: {said}");
            assert!(lied.load(std::sync::atomic::Ordering::Relaxed), "{what}");
            // An answer can have made it go, and it can have arrived.
            scene.github.be_honest();
            scene.sync().unwrap();
            store
                .remove_files(&ReleaseRef::from(&scene.known(&one)))
                .unwrap();
        }
    }

    // As long as GitHub says, so that all of it is read and looked at.
    let signature = "ab".repeat(64);
    let fingerprint = "cd".repeat(16);
    let signed = |key: &str| json!({"key": key, "signature": signature}).to_string();
    for (name, text, words) in [
        ("release.sig", signed(TOKEN), "names no key"),
        ("release.sig", signed(&fingerprint), &*fingerprint),
        ("release.sig", TOKEN.into(), "can't be read"),
        ("release.json", TOKEN.into(), "doesn't match"),
    ] {
        let mut before = Vec::new();
        scene.change(|listed| {
            let asset = listed.asset(name);
            before = std::mem::replace(&mut asset.bytes, text.clone().into_bytes());
            asset.size = asset.bytes.len() as u64;
        });
        let said = all();
        assert!(!said.contains(TOKEN) && said.contains(words), "{said}");
        scene.change(|listed| {
            let asset = listed.asset(name);
            asset.size = before.len() as u64;
            asset.bytes = before;
        });
    }
}

#[test]
fn a_token_goes_with_its_source() {
    let scene = Private::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    // Left of a source that is gone. It must not be in the way, and not count.
    fs::write(scene.file("games"), "of somebody else").unwrap();
    store.rename_added(&id("apps"), &id("games")).unwrap();
    assert!(!scene.file("apps").exists());
    assert_eq!(
        fs::read_to_string(scene.file("games")).unwrap(),
        scene.text()
    );
    let Added::GitHub(games) = store.added(&id("games")).unwrap() else {
        panic!("it is no build server");
    };
    scene.give("Two");
    assert_eq!(sync::sync(store, &games).unwrap().new.len(), 1);

    // It stays while the source does.
    let kept = ReleaseRef {
        source: id("games"),
        ..ReleaseRef::from(&one)
    };
    store.set_pinned(&kept, true).unwrap();
    assert!(store.remove_added(&id("games")).is_err());
    assert!(scene.file("games").exists());
    store.set_pinned(&kept, false).unwrap();
    when_free(|| store.remove_added(&id("games")));
    assert!(!scene.file("games").exists());

    // The same source again starts without one, also if somebody took the first one away by hand.
    store.add_repository(&scene.linked).unwrap();
    assert!(store.token_state(&scene.linked).is_none());
    scene.set(TOKEN);
    fs::remove_file(store.root().join("github/apps.toml")).unwrap();
    let late = store.set_token(&scene.linked, &token(TOKEN)).unwrap_err();
    assert_eq!(late.kind, Kind::NotFound);
    store.add_repository(&scene.linked).unwrap();
    assert!(!scene.file("apps").exists());

    // One whose file can't be read takes its token along too.
    scene.set(TOKEN);
    fs::write(store.root().join("github/apps.toml"), "broken").unwrap();
    store.remove_added(&id("apps")).unwrap();
    assert!(!scene.file("apps").exists());
}

/// Whoever gets the name of a source has nothing of its token.
#[test]
fn a_token_never_counts_for_another_source_with_the_name() {
    let scene = Private::new();
    let store = &scene.launcher.store;
    scene.give("One");
    scene.sync().unwrap();
    // An older Rampe knows repositories and no tokens. It removes the one and adds the other.
    let path = store.root().join("github/apps.toml");
    let honest = fs::read_to_string(&path).unwrap();
    let elsewhere = GitHub::start();
    for text in [
        honest.replace(REPOSITORY, "owner/other"),
        honest.replace(&scene.github.url(), &elsewhere.url()),
    ] {
        fs::write(&path, text).unwrap();
        let Added::GitHub(other) = store.added(&id("apps")).unwrap() else {
            panic!("it is no build server");
        };
        scene.github.asked();
        let error = follow(&other).next(store).unwrap_err();
        assert!(error.message.contains("another repository"), "{error}");
        assert!(scene.github.asked().is_empty() && elsewhere.asked().is_empty());
        // Nobody who asked about the one before gives its token to this one.
        let late = store.set_token(&scene.linked, &token("x")).unwrap_err();
        assert_eq!(late.kind, Kind::NotFound);
    }
    fs::write(&path, &honest).unwrap();

    // One that gives the name to a build server. That one is asked without it.
    take_name(&scene);
    let sources = store.root().join("sources/apps.toml");
    let server = fs::read_to_string(&sources).unwrap();
    let server = server.replace("http://127.0.0.1:9", &elsewhere.url());
    fs::write(&sources, &server).unwrap();
    let linked = store.added(&id("apps")).unwrap();
    assert!(matches!(linked, Added::Server(_)));
    assert!(sync::sync(store, &linked).is_err());
    assert!(!elsewhere.asked().is_empty());
    assert_eq!(elsewhere.check_token(TOKEN), 0);
    // The repository is there again when that goes or gets another name, and has its token.
    store.rename_added(&id("apps"), &id("lab")).unwrap();
    assert!(!scene.file("lab").exists());
    scene.give("Two");
    assert!(!scene.sync().unwrap().new.is_empty());
    fs::write(&sources, &server).unwrap();
    when_free(|| store.remove_added(&id("apps")));
    scene.give("Three");
    assert!(!scene.sync().unwrap().new.is_empty());

    // What is left under a name is gone when a build server gets that.
    let machine = &scene.machine;
    fs::write(scene.file("more"), scene.text()).unwrap();
    store
        .add_source(&server_at("more", &elsewhere, machine))
        .unwrap();
    assert!(!scene.file("more").exists());
    fs::write(scene.file("again"), scene.text()).unwrap();
    store.rename_added(&id("more"), &id("again")).unwrap();
    assert!(!scene.file("again").exists());
}

fn server_at(name: &str, github: &GitHub, machine: &Machine) -> Linked {
    let url = github.url().parse().unwrap();
    Linked::new(id(name), url, vec![machine.key()])
}

/// A computer can stop between any two steps, and an older Rampe can give away either name then.
#[test]
fn a_rename_that_was_interrupted_loses_no_token() {
    let journal = r#"{"from": "apps", "to": "games"}"#;
    for steps in 0..=3 {
        for taken in [None, Some("apps"), Some("games")] {
            // Then the repository has its new name already, and this version takes no used one.
            if steps == 3 && taken == Some("games") {
                continue;
            }
            let what = format!("after {steps} steps, {taken:?} taken");
            let scene = Private::new();
            let store = &scene.launcher.store;
            let root = store.root().to_owned();
            scene.give("One");
            scene.sync().unwrap();
            fs::write(root.join("github/rename.json"), journal).unwrap();
            let moves = [
                ("tokens/apps", "tokens/games"),
                ("releases/apps", "releases/games"),
                ("github/apps.toml", "github/games.toml"),
            ];
            for (from, to) in &moves[..steps] {
                fs::rename(root.join(from), root.join(to)).unwrap();
            }
            if let Some(taken) = taken {
                take_name(&scene);
                let to = root.join(format!("sources/{taken}.toml"));
                fs::rename(root.join("sources/apps.toml"), to).unwrap();
            }
            // A cleanup in between takes none for lost.
            when_free(|| store.clean_by_policy(Timestamp::now(), false));
            assert!(!root.join("github/rename.json").exists(), "{what}");
            let name = if taken == Some("games") {
                "apps"
            } else {
                "games"
            };
            let Added::GitHub(now) = store.added(&id(name)).unwrap() else {
                panic!("{what}: the repository has the free name");
            };
            assert_eq!(fs::read_dir(scene.file("")).unwrap().count(), 1, "{what}");
            scene.give("Two");
            follow(&now).next(store).unwrap();
            assert_eq!(scene.launcher.titles(name).len(), 2, "{what}");
        }
    }
}

/// The repository keeps its name if its new one can't be had, and its token too.
#[test]
fn a_rename_that_cannot_be_finished_leaves_the_token() {
    let journal = r#"{"from": "apps", "to": "games"}"#;
    // Something is where its releases should go.
    let scene = Private::new();
    let store = &scene.launcher.store;
    let root = store.root();
    scene.give("One");
    scene.sync().unwrap();
    fs::create_dir_all(root.join("releases/games")).unwrap();
    fs::write(root.join("releases/games/mine"), "").unwrap();
    fs::write(root.join("github/rename.json"), journal).unwrap();
    let _ = store.remove_token(&id("more"));
    assert!(!root.join("github/rename.json").exists());
    assert!(scene.file("apps").exists() && !scene.file("games").exists());
    scene.sync().unwrap();

    // A build server has the new name, and something of a token is there.
    fs::remove_file(root.join("releases/games/mine")).unwrap();
    take_name(&scene);
    fs::rename(
        root.join("sources/apps.toml"),
        root.join("sources/games.toml"),
    )
    .unwrap();
    fs::write(scene.file("games"), "of somebody else").unwrap();
    fs::write(root.join("github/rename.json"), journal).unwrap();
    assert!(!store.remove_token(&id("more")).unwrap());
    assert_eq!(
        fs::read_to_string(scene.file("apps")).unwrap(),
        scene.text()
    );
    fs::remove_file(root.join("sources/games.toml")).unwrap();

    // Nobody can say which name it has. A cleanup takes nothing for lost then.
    fs::rename(scene.file("apps"), scene.file("games")).unwrap();
    fs::create_dir(root.join("github/rename.json")).unwrap();
    let _ = store.clean_by_policy(Timestamp::now(), false);
    assert!(scene.file("games").exists());
}

/// What can't be seen for a moment is not gone, and nothing of it is removed.
#[test]
fn a_source_that_cannot_be_seen_loses_nothing() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let scene = Private::new();
    let store = &scene.launcher.store;
    let root = store.root();
    scene.give("One");
    scene.sync().unwrap();
    let kept = ["tokens/apps", "building/apps.toml", "prepare/apps.toml"];
    for dir in ["building", "prepare"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("apps.toml"), "of apps").unwrap();
    }
    let nothing_goes = || {
        let _ = store.clean_by_policy(Timestamp::now(), false);
        let machine = &scene.machine;
        assert_eq!(
            store.add_source(&server("apps", machine)).unwrap_err().kind,
            Kind::Io
        );
        assert_eq!(
            store.add_repository(&scene.linked).unwrap_err().kind,
            Kind::Io
        );
        assert_eq!(store.remove_added(&id("apps")).unwrap_err().kind, Kind::Io);
        assert_eq!(store.added(&id("apps")).unwrap_err().kind, Kind::Io);
        for path in kept {
            assert!(root.join(path).exists(), "{path}");
        }
        assert!(!root.join("sources/apps.toml").exists());
    };
    // It is a link to another disk, which isn't there now.
    let (dir, disk) = (root.join("github"), root.join("disk"));
    fs::rename(&dir, &disk).unwrap();
    symlink("disk", &dir).unwrap();
    scene.sync().unwrap();
    fs::rename(&disk, root.join("away")).unwrap();
    nothing_goes();
    fs::remove_file(&dir).unwrap();
    fs::rename(root.join("away"), &dir).unwrap();
    // The file itself is one.
    let file = dir.join("apps.toml");
    fs::rename(&file, root.join("away")).unwrap();
    symlink("../nowhere", &file).unwrap();
    nothing_goes();
    fs::remove_file(&file).unwrap();
    fs::rename(root.join("away"), &file).unwrap();
    // Nobody may look. Root may.
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&dir).is_err() {
        nothing_goes();
    }
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    scene.sync().unwrap();
}

/// Whoever crashes between writing a token and moving it into place leaves a copy.
#[test]
fn no_copy_of_a_token_stays() {
    let scene = Private::new();
    let store = &scene.launcher.store;
    let left = store.root().join("tmp/0123456789abcdef");
    let crash = || {
        fs::create_dir_all(&left).unwrap();
        fs::write(left.join(".lock"), "").unwrap();
        fs::write(left.join("token"), scene.text()).unwrap();
    };
    crash();
    scene.set(TOKEN);
    assert!(!left.exists());
    crash();
    assert!(store.remove_token(&id("apps")).unwrap());
    assert!(!left.exists());
    // Also if there is no other.
    crash();
    assert!(!store.remove_token(&id("apps")).unwrap());
    assert!(!left.exists());
    crash();
    when_free(|| store.remove_added(&id("apps")));
    assert!(!left.exists());
}

/// An older Rampe removes and renames a repository and leaves its token.
#[test]
fn a_cleanup_removes_tokens_of_nobody() {
    let scene = Private::new();
    let store = &scene.launcher.store;
    fs::write(scene.file("gone"), scene.text()).unwrap();
    store.clean_by_policy(Timestamp::now(), true).unwrap();
    assert!(scene.file("gone").exists());
    // A repository that can't be read or is hidden now is still there.
    fs::write(scene.file("broken"), scene.text()).unwrap();
    fs::write(store.root().join("github/broken.toml"), "broken").unwrap();
    take_name(&scene);
    store.clean_by_policy(Timestamp::now(), false).unwrap();
    assert!(!scene.file("gone").exists());
    assert!(scene.file("apps").exists() && scene.file("broken").exists());
    // Whoever doesn't want to wait for that can take it away too.
    fs::write(scene.file("gone"), scene.text()).unwrap();
    assert!(store.remove_token(&id("gone")).unwrap());
}

// Somebody who wants to know now, and what a window needs to know

/// Follows it, with an hour between two looks, until `next` returned once.
fn waiting(scene: &Scene) -> Follow {
    let every = Duration::from_secs(3600);
    let mut follow = Follow::at_pace(scene.linked.clone(), Pace { every, ..pace() });
    let _ = follow.next(&scene.launcher.store);
    scene.github.asked();
    follow
}

/// What `next` gives if somebody asks for a look while it waits.
fn look_now(scene: &Private, follow: &mut Follow) -> Result<Synced> {
    let handle = follow.handle().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.look_now();
        });
        scene.soon(|| follow.next(&scene.launcher.store))
    })
}

#[test]
fn whoever_wants_to_know_now_hears_it_also_if_nothing_is_new() {
    let scene = Private(Scene::new());
    scene.give("Good");
    let bad = scene.give("Bad");
    scene.github.change(|releases| {
        let files = releases.iter_mut().find(|r| r.tag == tag_of(&bad));
        files.unwrap().asset("release.sig").bytes = vec![0; 64];
    });
    let mut follow = waiting(&scene);
    let before = follow.handle().unwrap().answered().unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let synced = look_now(&scene, &mut follow).unwrap();
    assert!(synced.new.is_empty() && synced.unfinished.is_none());
    // Still, and no question was spent on it.
    assert_eq!(synced.refused.len(), 1);
    assert_eq!(scene.github.asked().len(), 1);
    assert!(follow.answered().unwrap() > before);

    // One that has no files yet rests for a minute at least, but not for whoever asks.
    let new = scene.give("New");
    breaks(&scene, &new, "release.json", 404);
    for _ in 0..2 {
        let synced = look_now(&scene, &mut follow).unwrap();
        assert_eq!(synced.unfinished, Some(Unfinished::Missing));
        let asked = scene.github.asked().into_iter();
        assert_eq!(asked.filter(|a| a.path.contains("/assets/")).count(), 1);
    }
    scene.github.be_honest();
    assert_eq!(look_now(&scene, &mut follow).unwrap().new.len(), 1);
    let mut titles = scene.launcher.titles("apps");
    titles.sort();
    assert_eq!(titles, ["Good", "New"]);
}

/// What was asked for once is looked at once, and a press while GitHub rests is no question later.
#[test]
fn nobody_asks_before_the_time_that_github_named() {
    let scene = Private(Scene::new());
    scene.give("One");
    scene.github.lie(|_| Some(limited(429, &[])));
    let pace = Pace {
        least_rest: Duration::from_secs(2),
        every: Duration::from_secs(3600),
        ..pace()
    };
    let store = &scene.launcher.store;
    let mut follow = Follow::at_pace(scene.linked.clone(), pace);
    let synced = follow.next(store).unwrap();
    let Some(Unfinished::AskedTooOften { until }) = synced.unfinished else {
        panic!("{synced:?}");
    };
    assert_eq!(follow.answered(), None);
    scene.github.be_honest();
    scene.github.asked();
    assert_eq!(look_now(&scene, &mut follow).unwrap().new.len(), 1);
    assert!(Timestamp::now().as_second() >= until.as_second());
    // The list, the tag's two files, and nothing for the press.
    let lists = scene.github.asked().into_iter();
    assert_eq!(lists.filter(|a| a.path.contains("page=1")).count(), 1);
}

/// A window that closes stops this, and a thread that goes on for a moment asks nothing more.
#[test]
fn nobody_asks_after_it_was_stopped() {
    let scene = Private(Scene::new());
    scene.give("One");
    let every = Duration::from_millis(400);
    let mut follow = Follow::at_pace(scene.linked.clone(), Pace { every, ..pace() });
    follow.next(&scene.launcher.store).unwrap();
    scene.github.asked();
    let handle = follow.handle().unwrap();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            handle.stop();
        });
        let start = std::time::Instant::now();
        assert!(follow.next(&scene.launcher.store).is_err());
        assert!(start.elapsed() < every);
    });
    std::thread::sleep(every);
    follow.handle().unwrap().look_now();
    assert!(follow.next(&scene.launcher.store).is_err());
    assert!(scene.github.asked().is_empty());
}

/// What a person can do about it is told by the kind and not by the words.
#[test]
fn each_trouble_with_a_token_has_its_kind() {
    use rampe_core::TokenTrouble::{Missing, NotAllowed, Refused, Unusable};
    let scene = Private::without_token();
    scene.give("One");
    let trouble = || scene.sync().unwrap_err().token_trouble();
    assert_eq!(trouble(), Some(Missing));
    scene.set(TOKEN);
    for (status, expected) in [
        (401, Some(Refused)),
        (403, Some(NotAllowed)),
        (404, Some(NotAllowed)),
        (500, None),
    ] {
        scene.github.lie(move |_| Some(Answer::new(status)));
        assert_eq!(trouble(), expected, "{status}");
    }

    // It rests for an hour after that, unless somebody wants to know now.
    scene.github.lie(|_| Some(Answer::new(401)));
    let mut follow = waiting(&scene);
    scene.github.be_honest();
    assert_eq!(look_now(&scene, &mut follow).unwrap().new.len(), 1);

    let open = std::os::unix::fs::PermissionsExt::from_mode(0o644);
    fs::set_permissions(scene.file("apps"), open).unwrap();
    scene.github.asked();
    assert_eq!(trouble(), Some(Unusable));
    assert!(scene.github.asked().is_empty());
}

// What is prepared of a repository

fn all_of_it() -> SourceChange {
    SourceChange {
        new_apps: Some(Preparation::All),
        ..SourceChange::default()
    }
}

/// The disk that runs these tests may be as full as it likes.
fn careless() -> Care {
    Care {
        margin: Margin {
            bytes: 0,
            percent: 0,
        },
        ..Care::default()
    }
}

#[test]
fn a_release_of_a_repository_is_prepared() {
    let scene = Private::new();
    let store = &scene.launcher.store;
    let one = scene.give("One");
    scene.sync().unwrap();
    let care = careless();
    let next = || {
        let ahead = store.look_ahead(&Target::current(), &care, Timestamp::now(), &|_| false);
        ahead.unwrap().next
    };
    assert!(next().is_none());
    let demo = SourceChange {
        apps: [(id("demo"), Preparation::Newest)].into(),
        ..SourceChange::default()
    };
    let changed = store.change_source(&id("apps"), &demo).unwrap();
    assert_eq!(store.added(&id("apps")).unwrap(), changed);
    assert!(changed.is_same(&scene.linked.clone().into()));
    let release = next().unwrap();
    assert_eq!(release.record(), one.record());
    let mut go_on = |_| ControlFlow::Continue(());
    let now = Timestamp::now();
    store
        .prepare_ahead(&release, &Target::current(), &care, now, &mut go_on)
        .unwrap();
    assert!(store.is_unpacked(&release, &Target::current()));
    assert!(next().is_none());
}

#[test]
fn what_is_prepared_counts_for_one_repository() {
    let scene = Scene::new();
    let store = &scene.launcher.store;
    let root = store.root();
    // Nobody there takes reports. That is refused before anything changes.
    for reports in [true, false] {
        let change = SourceChange {
            reports: Some(reports),
            ..all_of_it()
        };
        let error = store.change_source(&id("apps"), &change).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
    }
    let path = root.join("prepare/apps.toml");
    assert!(!path.exists());
    store.change_source(&id("apps"), &all_of_it()).unwrap();
    let kept = fs::read_to_string(&path).unwrap();
    let prepares = || {
        let added = store.added(&id("apps")).unwrap();
        !added.preparing().is_nothing()
    };
    assert!(prepares());

    /// How a Rampe reads it that prepares nothing of a repository.
    #[derive(serde::Deserialize)]
    struct Older {
        #[allow(dead_code)]
        url: String,
    }
    assert!(toml::from_str::<Older>(&kept).is_err());

    // Under the same name another one, which an older Rampe added, or a file that says too little.
    let about = root.join("github/apps.toml");
    let honest = fs::read_to_string(&about).unwrap();
    let theirs = Machine::new().key().to_string();
    for (from, to) in [
        (REPOSITORY, "owner/other"),
        (&*scene.github.url(), "http://127.0.0.1:9"),
        (&*scene.machine.key().to_string(), &*theirs),
    ] {
        fs::write(&about, honest.replace(from, to)).unwrap();
        assert!(!prepares(), "{to}");
    }
    fs::write(&about, &honest).unwrap();
    let url = format!("url = \"{}\"\n{kept}", scene.github.url());
    let api = format!("api = \"{}\"\n", scene.github.url());
    for bad in ["", "new_apps", &url, &kept.replace(&api, "")] {
        fs::write(&path, bad).unwrap();
        assert!(!prepares(), "{bad}");
    }
    fs::write(&path, &kept).unwrap();
    assert!(prepares());

    // It goes along, and it goes when its source goes. Whoever gets the name has nothing of it.
    let renamed = when_free(|| store.rename_added(&id("apps"), &id("games")));
    assert_eq!(renamed.preparing().new_apps, Preparation::All);
    assert!(!path.exists());
    when_free(|| store.remove_added(&id("games")));
    assert!(!root.join("prepare/games.toml").exists());
    fs::write(&path, &kept).unwrap();
    store.add_repository(&scene.linked).unwrap();
    assert!(!prepares() && !path.exists());
}
