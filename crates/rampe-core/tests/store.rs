//! The way from a manifest to a running app, and everything that must stop on it.

use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use rampe_core::ahead::{Care, Margin};
use rampe_core::cleanup::{Decision, Detail, Pace, Policy, Reason, Settings, explain_blocked};
use rampe_core::keys::PublicKey;
use rampe_core::linked::{Linked, Preparation, Preparing, SourceChange};
use rampe_core::model::{Id, Payload, Target};
use rampe_core::release::{Release, Unverified};
use rampe_core::repositories::LinkedRepository;
use rampe_core::run::{self, Outcome};
use rampe_core::source::{Directory, Source, TrustedSource};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
use rampe_core::token::Token;
use rampe_core::{Kind, Result, publish};

const APP: &str = r#"#!/bin/sh
echo "args: $*"
echo "variant: ${RAMPE_VARIANT-none} look: ${LOOK-none} store: ${RAMPE_STORE-none}" >&2
echo saved > "$RAMPE_RUN_DIR/state.txt"
test -z "$1" || sleep "$1"
"#;

/// A machine that publishes the demo app.
struct Machine {
    _dir: tempfile::TempDir,
    store: Store,
    project: PathBuf,
}

impl Machine {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        store.create_key().unwrap();
        let project = dir.path().join("project");
        fs::create_dir(&project).unwrap();
        let target = Target::current();
        let manifest = format!(
            r#"
            [app]
            id = "demo"
            name = "Demo"
            [build.{target}]
            command = ["sh", "build.sh"]
            output = "out"
            [[action]]
            id = "play"
            label = "Play"
            run.{target}.command = ["app"]
            [[action]]
            id = "wait"
            label = "Wait"
            run.{target}.command = ["app", "30"]
            [[variant]]
            id = "garden"
            label = "Garden"
            args = ["", "look=garden"]
            env = {{ LOOK = "garden" }}
            "#
        );
        fs::write(project.join("rampe.toml"), manifest).unwrap();
        fs::write(
            project.join("build.sh"),
            "mkdir -p out && cp app data out/ && chmod +x out/app",
        )
        .unwrap();
        fs::write(project.join("app"), APP).unwrap();
        let machine = Machine {
            _dir: dir,
            store,
            project,
        };
        machine.set_data("1");
        machine
    }

    /// Makes the next release differ from the last.
    fn set_data(&self, data: &str) {
        fs::write(self.project.join("data"), data).unwrap();
    }

    fn publish(&self) -> Release {
        let request = publish::Request {
            manifest: self.project.join("rampe.toml"),
            ..publish::Request::default()
        };
        let plan = publish::plan(request).unwrap();
        publish::publish(&self.store, &plan, &mut |_| {}).unwrap()
    }

    fn local(&self) -> TrustedSource {
        TrustedSource::local(&self.store).unwrap()
    }

    fn blob(&self, release: &Release) -> PathBuf {
        let sha = &release.record().payloads[0].sha256;
        self.store.root().join("blobs").join(sha.as_str())
    }

    fn record(&self, release: &Release) -> PathBuf {
        let id = release.record().release.as_str();
        let root = self.store.root();
        root.join("releases/local/demo")
            .join(id)
            .join("release.json")
    }
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

fn offer(machine: &Machine) -> Directory {
    Directory::new(machine.store.root(), id(Store::LOCAL))
}

/// A launcher that knows `machine` as the source `lab`.
fn launcher(dir: &Path, machine: &Machine) -> (Store, TrustedSource) {
    let keys = vec![machine.store.public_key().unwrap()];
    let source = offer(machine);
    let store = Store::open(&dir.join("launcher")).unwrap();
    add(&store, "lab", keys.clone());
    (store, TrustedSource::new(id("lab"), keys, source))
}

fn add(store: &Store, name: &str, keys: Vec<PublicKey>) {
    let url = "https://lab.example.com".parse().unwrap();
    let linked = Linked::new(id(name), url, keys);
    store.add_source(&linked).unwrap();
}

fn prepare_error(store: &Store, source: &TrustedSource, release: &Release) -> rampe_core::Error {
    let result = store.prepare(source, release, &Target::current());
    result.err().expect("the build must not be usable")
}

const STRICT: Policy = Policy {
    keep_newest: 0,
    keep_days: 0,
    max_total_mb: 1000,
    max_reports: 1000,
    max_reports_mb: 1000,
};

fn now() -> jiff::Timestamp {
    jiff::Timestamp::now()
}

/// When nothing counts any more as fetched or run lately.
fn tomorrow() -> jiff::Timestamp {
    now() + jiff::SignedDuration::from_hours(25)
}

#[test]
fn a_release_travels_from_a_source_and_runs() {
    let machine = Machine::new();
    let published = machine.publish();
    let dir = tempfile::tempdir().unwrap();
    let (store, source) = launcher(dir.path(), &machine);

    let listing = source.releases().unwrap();
    assert!(listing.refused.is_empty());
    let release = &listing.releases[0];
    assert_eq!(release.record(), published.record());

    let build = store.prepare(&source, release, &Target::current()).unwrap();
    let request = run::Request {
        variant: Some(id("garden")),
        note: Some("looks fine".into()),
        ..run::Request::default()
    };
    let running = run::start(&store, build, request, None).unwrap();
    let record = running.wait(&AtomicBool::new(false)).unwrap();
    assert_eq!(record.outcome, Outcome::Exited { code: 0 });
    assert_eq!(record.release.source, id("lab"));
    assert_eq!(record.files[0].path, "state.txt");
    let log = fs::read_to_string(store.run_dir(&record.run).join("output.log")).unwrap();
    assert_eq!(
        log,
        "args:  look=garden\nvariant: garden look: garden store: none\n"
    );
    let read = store.run(record.run.as_str()).unwrap();
    assert_eq!(read.note.as_deref(), Some("looks fine"));

    // Extra arguments come last, exactly as they were given, and never through a shell.
    let args = [
        "",
        "--seed=7",
        "a b",
        "$(id) `id`",
        "RAMPE_RUN_DIR=/",
        "\u{1b}é\n",
    ];
    let request = run::Request {
        variant: Some(id("garden")),
        args: args.map(str::to_owned).to_vec(),
        ..run::Request::default()
    };
    let build = store.prepare(&source, release, &Target::current()).unwrap();
    let running = run::start(&store, build, request, None).unwrap();
    let record = running.wait(&AtomicBool::new(false)).unwrap();
    assert_eq!(record.args, args);
    assert_eq!(store.run(record.run.as_str()).unwrap().args, args);
    // Into the run's own directory, whatever an argument says.
    assert_eq!(record.files[0].path, "state.txt");
    let log = fs::read_to_string(store.run_dir(&record.run).join("output.log")).unwrap();
    let expected = format!("args:  look=garden {}\nvariant: garden", args.join(" "));
    assert!(log.starts_with(&expected), "{log:?}");
    for bad in [
        vec!["a\0b".to_owned()],
        vec![String::new(); 1001],
        vec!["x".repeat(65_537)],
    ] {
        let request = run::Request {
            args: bad,
            ..run::Request::default()
        };
        let build = store.prepare(&source, release, &Target::current()).unwrap();
        let error = run::start(&store, build, request, None).err().unwrap();
        assert_eq!(error.kind, Kind::Invalid);
    }
    assert_eq!(store.runs().unwrap().len(), 2);

    // The source may go away, what is prepared still runs.
    fs::remove_file(machine.blob(release)).unwrap();
    store.prepare(&source, release, &Target::current()).unwrap();
}

/// A project whose release `main` published before format 2 existed: `tests/format-1` has its
/// manifest, and the record, signature and public key that came of it.
fn older_project(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let out = dir.join("dist");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("sunward"), "#!/bin/sh\necho \"$@\"\n").unwrap();
    fs::set_permissions(out.join("sunward"), fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = dir.join("rampe.toml");
    fs::write(&manifest, include_str!("format-1/rampe.toml")).unwrap();
    manifest
}

const OLDER_RECORD: &str = include_str!("format-1/release.json");

#[test]
fn a_release_without_new_things_is_written_as_before() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    store.create_key().unwrap();
    let older: serde_json::Value = serde_json::from_str(OLDER_RECORD).unwrap();
    let text = |name: &str| older[name].as_str().unwrap().to_owned();
    let mut plan = publish::plan(publish::Request {
        manifest: older_project(&dir.path().join("project")),
        title: Some(text("title")),
        notes: text("notes"),
        version: Some(text("version")),
        // Its manifest has `[source]`, and it is in no repository.
        no_source: true,
        ..publish::Request::default()
    })
    .unwrap();
    // There is no repository around it.
    assert_eq!(plan.commit, None);
    plan.commit = serde_json::from_value(older["commit"].clone()).unwrap();
    let release = publish::publish(&store, &plan, &mut |_| {}).unwrap();
    let record = release.record();
    let path = format!("releases/local/sunward/{}/release.json", record.release);
    let written = fs::read_to_string(store.root().join(path)).unwrap();

    // Only its name and time are its own.
    let written = written
        .replace(record.release.as_str(), &text("release"))
        .replace(&record.created.to_string(), &text("created"));
    assert_eq!(written, OLDER_RECORD);
}

#[test]
fn an_older_release_is_still_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    Store::open(&root).unwrap();
    let release = root.join("releases/lab/sunward/20261222-174634-cbaa60");
    fs::create_dir_all(&release).unwrap();
    fs::write(release.join("release.json"), OLDER_RECORD).unwrap();
    let signature = include_bytes!("format-1/release.sig");
    fs::write(release.join("release.sig"), signature).unwrap();
    let key = include_str!("format-1/publish.pub").trim().parse().unwrap();
    let source = TrustedSource::new(id("lab"), vec![key], Directory::new(&root, id("lab")));
    let listing = source.releases().unwrap();
    assert!(listing.refused.is_empty(), "{:?}", listing.refused);
    assert_eq!(listing.releases[0].record().format, 1);
}

#[test]
fn publishing_for_one_platform_leaves_no_loose_ends() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    store.create_key().unwrap();
    let manifest = older_project(&dir.path().join("project"));
    // The tour is only for Macs, and so is what is only for the tour.
    let text = include_str!("format-1/rampe.toml")
        .replace("id = \"flat\"", "id = \"flat\"\nactions = [\"tour\"]")
        .replace("args = [", "actions = [\"tour\", \"play\"]\nargs = [");
    fs::write(&manifest, text).unwrap();
    let publish = |targets: &[&str]| {
        let plan = publish::plan(publish::Request {
            manifest: manifest.clone(),
            targets: targets.iter().map(|t| t.parse().unwrap()).collect(),
            no_source: true,
            ..publish::Request::default()
        });
        publish::publish(&store, &plan.unwrap(), &mut |_| {}).unwrap()
    };
    let all = publish(&[]);
    assert_eq!((all.record().format, all.record().variants.len()), (2, 2));
    let linux = publish(&["linux-x86_64"]);
    let [garden] = &linux.record().variants[..] else {
        panic!("{:?}", linux.record().variants)
    };
    assert_eq!(garden.actions, Some(vec![id("play")]));
}

#[test]
fn a_key_counts_only_for_its_source() {
    let [ours, theirs] = [Machine::new(), Machine::new()];
    let release = ours.publish();
    theirs.publish();
    let key = |machine: &Machine| machine.store.public_key().unwrap();

    // Both keys are trusted, each for its own source. Swapped, everything is refused.
    let good = TrustedSource::new(id("ours"), vec![key(&ours)], offer(&ours));
    assert_eq!(good.releases().unwrap().releases.len(), 1);
    for swapped in [
        TrustedSource::new(id("theirs"), vec![key(&theirs)], offer(&ours)),
        TrustedSource::new(id("ours"), vec![key(&ours)], offer(&theirs)),
        TrustedSource::new(id("nobody"), vec![], offer(&ours)),
    ] {
        let listing = swapped.releases().unwrap();
        assert!(listing.releases.is_empty());
        assert!(listing.refused[0].reason.contains("trusted"));
    }
    let theirs = TrustedSource::new(id("theirs"), vec![key(&theirs)], offer(&ours));
    let error = theirs
        .release(&id("demo"), &release.record().release)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Refused);
    // A release verified for one source can't be fetched through another either.
    assert_eq!(
        prepare_error(&ours.store, &theirs, &release).kind,
        Kind::Invalid
    );
}

#[test]
fn a_changed_record_is_listed_as_refused() {
    let machine = Machine::new();
    let release = machine.publish();
    let path = machine.record(&release);
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("\"app\"\n", "\"data\"\n")).unwrap();
    assert_ne!(fs::read_to_string(&path).unwrap(), text);
    let listing = machine.local().releases().unwrap();
    assert!(listing.releases.is_empty());
    assert!(listing.refused[0].reason.contains("changed after signing"));
}

#[test]
fn a_genuine_release_under_another_id_is_refused() {
    let machine = Machine::new();
    let release = machine.publish();
    let dir = machine.record(&release);
    let dir = dir.parent().unwrap();
    fs::rename(dir, dir.with_file_name("99991231-235959-ffffff")).unwrap();
    let listing = machine.local().releases().unwrap();
    assert!(listing.refused[0].reason.contains("signed as"));
}

#[test]
fn changed_payloads_never_unpack() {
    type Change = fn(&mut Vec<u8>);
    let cases: [(Change, &str); 3] = [
        (|bytes| bytes[20] ^= 1, "SHA-256 differs"),
        (|bytes| bytes.truncate(bytes.len() - 1), "ends after"),
        (|bytes| bytes.push(0), "larger than"),
    ];
    for (change, expected) in cases {
        let machine = Machine::new();
        let release = machine.publish();
        let path = machine.blob(&release);
        let mut bytes = fs::read(&path).unwrap();
        change(&mut bytes);
        fs::write(&path, bytes).unwrap();

        // Fetched by a launcher: nothing of it stays.
        let dir = tempfile::tempdir().unwrap();
        let (store, source) = launcher(dir.path(), &machine);
        let offered = source.releases().unwrap().releases.remove(0);
        let error = prepare_error(&store, &source, &offered);
        assert_eq!(error.kind, Kind::Refused);
        assert!(error.message.contains(expected), "{error}");
        for part in ["blobs", "partial", "builds", "tmp"] {
            assert!(names(&store.root().join(part)).is_empty(), "{part}");
        }

        // Damaged in the store itself, after it was accepted.
        let error = prepare_error(&machine.store, &machine.local(), &release);
        assert!(error.message.contains(expected), "{error}");
        assert!(names(&machine.store.root().join("builds")).is_empty());
        let state = machine.store.check_file(&release.record().payloads[0]);
        assert!(matches!(state.unwrap(), FileState::Damaged { .. }));
    }
}

/// A source whose connection breaks after some bytes.
struct Interrupted(Directory);

impl Source for Interrupted {
    fn releases(&self) -> Result<Vec<(Id, Id)>> {
        self.0.releases()
    }
    fn signed_record(&self, app: &Id, release: &Id) -> Result<Unverified> {
        self.0.signed_record(app, release)
    }
    fn blob(&self, app: &Id, release: &Id, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        Ok(Box::new(
            self.0.blob(app, release, payload, from)?.take(100),
        ))
    }
}

#[test]
fn a_truncated_download_is_refused_and_can_be_repeated() {
    let machine = Machine::new();
    let release = machine.publish();
    let dir = tempfile::tempdir().unwrap();
    let (store, good) = launcher(dir.path(), &machine);
    let keys = vec![machine.store.public_key().unwrap()];
    let broken = Interrupted(offer(&machine));
    let broken = TrustedSource::new(id("lab"), keys, broken);
    let release = broken
        .release(&id("demo"), &release.record().release)
        .unwrap();
    let error = prepare_error(&store, &broken, &release);
    assert!(error.message.contains("ends after 100 of"), "{error}");
    store.prepare(&good, &release, &Target::current()).unwrap();
}

#[test]
fn a_download_can_be_stopped_and_goes_on_from_there() {
    let machine = Machine::new();
    let release = machine.publish();
    let dir = tempfile::tempdir().unwrap();
    let (store, source) = launcher(dir.path(), &machine);
    let release = source
        .release(&id("demo"), &release.record().release)
        .unwrap();
    let here = Target::current();
    let error = store
        .download(&source, &release, &here, &mut |_| ControlFlow::Break(()))
        .unwrap_err();
    assert!(error.message.contains("was stopped after"), "{error}");
    assert_ne!(store.state(&release, &here), State::Ready);
    assert_eq!(names(&store.root().join("partial")).len(), 1);
    store
        .download(&source, &release, &here, &mut |_| ControlFlow::Continue(()))
        .unwrap();
    assert_eq!(store.state(&release, &here), State::Ready);
    assert!(names(&store.root().join("partial")).is_empty());
}

#[test]
fn a_source_cannot_replace_a_known_release() {
    let machine = Machine::new();
    let release = machine.publish();
    let dir = tempfile::tempdir().unwrap();
    let (store, source) = launcher(dir.path(), &machine);
    let offered = source.releases().unwrap().releases.remove(0);
    store
        .prepare(&source, &offered, &Target::current())
        .unwrap();
    // The launcher's own copy differs from what the source says now.
    let release = release.record().release.as_str();
    let copy = store.root().join("releases/lab/demo").join(release);
    fs::write(copy.join("release.json"), "{}").unwrap();
    let error = prepare_error(&store, &source, &offered);
    assert!(error.message.contains("never changes"), "{error}");
}

#[test]
fn cleanup_keeps_the_record_and_says_expired() {
    let machine = Machine::new();
    let release = machine.publish();
    let store = &machine.store;
    let here = Target::current();
    drop(store.prepare(&machine.local(), &release, &here).unwrap());

    let planned = store.clean(&STRICT, tomorrow(), true).unwrap();
    assert_eq!(planned.releases[0].reason, Reason::Old);
    assert_eq!(store.state(&release, &here), State::Ready);

    let cleaned = store.clean(&STRICT, tomorrow(), false).unwrap();
    assert_eq!(cleaned.releases, planned.releases);
    assert!(cleaned.total_after < cleaned.total_before);
    assert_eq!(store.state(&release, &here), State::Expired);
    assert_eq!(machine.local().releases().unwrap().releases.len(), 1);
    let error = prepare_error(store, &machine.local(), &release);
    assert_eq!(error.kind, Kind::Unavailable);
    assert!(error.message.contains("expired"), "{error}");
}

#[test]
fn shared_files_survive_until_the_last_release_goes() {
    let machine = Machine::new();
    let store = &machine.store;
    let [one, two] = [machine.publish(), machine.publish()];
    assert_eq!(machine.blob(&one), machine.blob(&two));
    store.set_pinned(&ReleaseRef::from(&two), true).unwrap();
    store.clean(&STRICT, now(), false).unwrap();
    assert!(machine.blob(&two).exists());
    store.remove(&ReleaseRef::from(&one)).unwrap();
    assert!(machine.blob(&two).exists());

    let two = ReleaseRef::from(&two);
    assert_eq!(store.remove(&two).unwrap_err().kind, Kind::Busy);
    store.set_pinned(&two, false).unwrap();
    store.remove(&two).unwrap();
    assert!(names(&store.root().join("blobs")).is_empty());
    assert!(store.release_refs().unwrap().is_empty());
}

#[test]
fn nothing_goes_while_it_is_prepared_or_runs() {
    let machine = Machine::new();
    let release = machine.publish();
    let name = ReleaseRef::from(&release);
    let store = &machine.store;
    let is_kept = || {
        let cleaned = store.clean(&STRICT, tomorrow(), false).unwrap();
        assert_eq!(cleaned.releases[0].reason, Reason::InUse);
        assert_eq!(cleaned.releases[0].detail, None);
        assert_eq!(store.remove(&name).unwrap_err().kind, Kind::Busy);
    };
    let build = store
        .prepare(&machine.local(), &release, &Target::current())
        .unwrap();
    is_kept();

    let request = run::Request {
        action: Some(id("wait")),
        ..run::Request::default()
    };
    let running = run::start(store, build, request, None).unwrap();
    is_kept();
    assert_eq!(store.runs().unwrap()[0].outcome, Outcome::Running);

    // Stopping it ends the script and its `sleep`, long before the 30 seconds.
    let record = running.wait(&AtomicBool::new(true)).unwrap();
    assert!(matches!(record.outcome, Outcome::Killed { .. }));
    // The other tests start processes too, and one of them can hold a copy of the lock until its
    // own program starts. macOS looks at a new program first, which can take a while. So it may take
    // more than one look, but never as long as the `sleep`.
    let gone = || {
        let cleaned = store.clean(&STRICT, tomorrow(), false).unwrap();
        cleaned.releases[0].reason == Reason::Old
    };
    assert!((0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        gone()
    }));
    assert_eq!(store.runs().unwrap().len(), 1);
}

/// Also what the app starts in the moment in which it is stopped.
#[test]
fn nothing_of_an_app_survives_that_it_is_stopped() {
    let machine = Machine::new();
    let release = machine.publish();
    let store = &machine.store;
    let mut runs = Vec::new();
    for delay in 0..20 {
        let build = store.prepare(&machine.local(), &release, &Target::current());
        let request = run::Request {
            action: Some(id("wait")),
            ..run::Request::default()
        };
        let running = run::start(store, build.unwrap(), request, None).unwrap();
        std::thread::sleep(Duration::from_millis(delay));
        let record = running.wait(&AtomicBool::new(true)).unwrap();
        assert!(matches!(record.outcome, Outcome::Killed { .. }));
        runs.push(record.run);
    }
    // Each process of a run holds the lock of the run. The `sleep` would for 30 seconds.
    let ended = |run: &Id| {
        let lock = store.root().join("runs").join(run.as_str()).join("lock");
        let lock = fs::File::open(lock).unwrap();
        (0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            lock.try_lock_shared().is_ok()
        })
    };
    let left: Vec<_> = runs.iter().filter(|run| !ended(run)).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn unknown_actions_and_variants_name_the_known_ones() {
    let machine = Machine::new();
    let release = machine.publish();
    let start = |request| {
        let build = machine
            .store
            .prepare(&machine.local(), &release, &Target::current());
        run::start(&machine.store, build.unwrap(), request, None)
            .err()
            .unwrap()
    };
    let error = start(run::Request {
        action: Some(id("fly")),
        ..run::Request::default()
    });
    assert!(error.message.contains("play, wait"), "{error}");
    let error = start(run::Request {
        variant: Some(id("desert")),
        ..run::Request::default()
    });
    assert!(error.message.contains("garden"), "{error}");
    assert!(machine.store.runs().unwrap().is_empty());
}

#[test]
fn publishing_and_cleaning_at_once_loses_nothing() {
    let machines = [Machine::new(), Machine::new(), Machine::new()];
    // Three projects publish into one store.
    let shared = &machines[0].store;
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let publishers: Vec<_> = machines
            .iter()
            .enumerate()
            .map(|(number, machine)| {
                scope.spawn(move || {
                    for round in 0..8 {
                        machine.set_data(&format!("{number} {round}"));
                        let request = publish::Request {
                            manifest: machine.project.join("rampe.toml"),
                            ..publish::Request::default()
                        };
                        let plan = publish::plan(request).unwrap();
                        publish::publish(shared, &plan, &mut |_| {}).unwrap();
                    }
                })
            })
            .collect();
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                shared.clean(&Policy::default(), now(), false).unwrap();
            }
        });
        for publisher in publishers {
            publisher.join().unwrap();
        }
        done.store(true, Ordering::Relaxed);
    });
    let listing = TrustedSource::local(shared).unwrap().releases().unwrap();
    assert_eq!(listing.releases.len(), 24);
    for release in &listing.releases {
        let state = shared.check_file(&release.record().payloads[0]).unwrap();
        assert_eq!(state, FileState::Ok);
    }

    let one = Policy {
        keep_newest: 1,
        ..STRICT
    };
    shared.clean(&one, now(), false).unwrap();
    assert_eq!(names(&shared.root().join("blobs")).len(), 1);
}

#[test]
fn what_a_crash_leaves_is_cleaned_up() {
    let machine = Machine::new();
    let release = machine.publish();
    let root = machine.store.root();
    // A process died while packing, and another between adding a file and its record.
    fs::create_dir(root.join("tmp/dead")).unwrap();
    fs::write(root.join("tmp/dead/.lock"), "").unwrap();
    fs::write(root.join("tmp/dead/half"), "half").unwrap();
    fs::write(root.join("blobs").join("ab".repeat(32)), "orphan").unwrap();
    // One download was broken off long ago, another one is under way, however slowly.
    let broken = root.join("partial").join("cd".repeat(32));
    fs::write(&broken, "broken").unwrap();
    let busy = root.join("partial").join("ef".repeat(32));
    let writer = fs::File::create(&busy).unwrap();
    writer.lock().unwrap();
    for path in [&broken, &busy] {
        set_age(path, Duration::from_secs(25 * 60 * 60));
    }
    let clean = |dry_run| {
        let store = &machine.store;
        store.clean(&Policy::default(), now(), dry_run).unwrap()
    };
    assert_eq!(clean(true).unreferenced, 12);
    assert_eq!(names(&root.join("partial")).len(), 2);
    let cleaned = clean(false);
    assert_eq!(cleaned.unreferenced, 12);
    assert!(names(&root.join("tmp")).is_empty());
    assert_eq!(names(&root.join("partial")), ["ef".repeat(32)]);
    assert_eq!(names(&root.join("blobs")).len(), 1);
    assert!(machine.blob(&release).exists());
}

fn set_policy(store: &Store, text: &str) {
    fs::write(store.root().join("policy.toml"), text).unwrap();
}

/// Makes a file look as old as it says, as far as a program can. The system still knows better.
fn set_age(path: &Path, age: Duration) {
    let file = fs::File::options().append(true).open(path).unwrap();
    file.set_modified(std::time::SystemTime::now() - age)
        .unwrap();
}

fn minutes(minutes: i64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_mins(minutes)
}

#[test]
fn an_automatic_cleanup_is_due_when_something_came_in_or_time_has_passed() {
    let machine = Machine::new();
    let store = &machine.store;
    let pace = Pace::default();
    let after = |number: i64| now() + minutes(number);
    // Whenever something is written into the policy, it takes ten minutes to count.
    let soon = |number: i64| after(11 + number);
    let due = |at| store.cleanup_due(&pace, at).unwrap();
    machine.publish();
    // Nobody asked for it, whatever else the policy says.
    assert!(!due(soon(0)));
    set_policy(store, "keep_newest = 1\nkeep_days = 0\n");
    assert!(!due(soon(0)));

    // Just written, so there is time to put a wrong number right.
    set_policy(store, "automatic = true\nkeep_newest = 1\nkeep_days = 0\n");
    assert!(!due(now()) && !due(after(9)));
    assert!(due(soon(0)));
    // Asking changes nothing, and a dry run is no cleanup.
    store.clean(&STRICT, now(), true).unwrap();
    assert!(due(soon(0)));
    assert_eq!(store.last_cleanup(), None);

    let mut nothing = |_: &_| panic!("nothing goes");
    let cleaned = store.clean_if_due(&pace, soon(0), &mut nothing).unwrap();
    assert_eq!(cleaned.unwrap().freed(), 0);
    let last = store.last_cleanup().unwrap();
    assert!(last.automatic && last.expired == 0 && last.freed == 0);
    assert!(!due(soon(0)) && !due(soon(59)) && due(soon(61)));
    // The clock was wrong then.
    assert!(due(soon(-61)));

    machine.set_data("2");
    machine.publish();
    assert!(due(soon(0)));
    let mut planned = None;
    let mut hear = |cleaned: &rampe_core::cleanup::Cleaned| {
        planned = Some(cleaned.expired().count());
        Ok(())
    };
    let cleaned = store.clean_if_due(&pace, soon(0), &mut hear).unwrap();
    let cleaned = cleaned.unwrap();
    assert_eq!((planned, cleaned.expired().count()), (Some(1), 1));
    let last = store.last_cleanup().unwrap();
    assert_eq!((last.expired, last.freed), (1, cleaned.freed()));
    assert!(last.freed > 0 && !due(soon(0)));
    // The same files again, in a new release.
    machine.publish();
    assert!(due(soon(0)));
    // One that somebody asked for counts too.
    store.clean_by_policy(soon(0), false).unwrap();
    assert!(!store.last_cleanup().unwrap().automatic && !due(soon(0)));

    // What can't be read is as good as none.
    fs::write(store.root().join("cleanup.json"), "{").unwrap();
    assert!(due(soon(0)));
    set_policy(store, "automatic = 1\n");
    assert_eq!(
        store.cleanup_due(&pace, now()).unwrap_err().kind,
        Kind::Invalid
    );
}

#[test]
fn an_automatic_cleanup_leaves_the_newest_whatever_the_policy_says() {
    let machine = Machine::new();
    let store = &machine.store;
    let old = machine.publish();
    machine.set_data("2");
    let new = machine.publish();
    set_policy(
        store,
        "automatic = true\nkeep_newest = 0\nkeep_days = 0\nmax_total_mb = 0\n",
    );

    let pace = Pace {
        settle: Duration::from_millis(400),
        ..Pace::default()
    };
    let settle = || std::thread::sleep(pace.settle + Duration::from_millis(50));
    settle();
    // Whoever writes it down can't, so nothing goes.
    let mut refuse = |_: &_| Err(rampe_core::Error::invalid("the log is full"));
    let error = store.clean_if_due(&pace, now(), &mut refuse);
    assert!(error.unwrap_err().message.contains("the log is full"));
    assert!(machine.blob(&old).exists() && store.last_cleanup().is_none());
    // Whoever asks all the time doesn't read the whole store each time.
    let mut never = |_: &_| panic!("it tries again at once");
    for store in [store, &store.clone()] {
        assert!(store.cleanup_due(&pace, now()).unwrap());
        assert!(
            store
                .clean_if_due(&pace, now(), &mut never)
                .unwrap()
                .is_none()
        );
    }

    settle();
    let cleaned = store.clean_if_due(&pace, now(), &mut |_| Ok(()));
    let cleaned = cleaned.unwrap().unwrap();
    assert_eq!(cleaned.releases[0].reason, Reason::Newest);
    assert!(!machine.blob(&old).exists() && machine.blob(&new).exists());
    // Who asks for it gets what the policy says.
    store.clean_by_policy(now(), false).unwrap();
    assert!(!machine.blob(&new).exists());
}

#[test]
fn never_two_cleanups_at_once() {
    let machine = Machine::new();
    let store = &machine.store;
    set_policy(store, "automatic = true\nkeep_newest = 1\nkeep_days = 0\n");
    let pace = Pace {
        interval: Duration::ZERO,
        settle: Duration::ZERO,
    };
    machine.publish();
    machine.set_data("2");
    machine.publish();
    let mut second = None;
    let first = store.clean_if_due(&pace, now(), &mut |_| {
        // In the middle of one, another process looks whether it should.
        let other = Store::open(store.root()).unwrap();
        second = Some(
            other
                .clean_if_due(&pace, now(), &mut |_| Ok(()))
                .unwrap()
                .is_some(),
        );
        Ok(())
    });
    assert!(first.unwrap().is_some());
    assert_eq!(second, Some(false));

    let (at_once, most) = (AtomicU32::new(0), AtomicU32::new(0));
    let done = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let own = Store::open(store.root()).unwrap();
                while done.load(Ordering::Relaxed) < 1 {
                    own.clean_if_due(&pace, now(), &mut |_| {
                        most.fetch_max(
                            at_once.fetch_add(1, Ordering::SeqCst) + 1,
                            Ordering::SeqCst,
                        );
                        std::thread::sleep(Duration::from_millis(5));
                        at_once.fetch_sub(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap();
                }
            });
        }
        for round in 0..10 {
            machine.set_data(&format!("round {round}"));
            machine.publish();
        }
        done.store(1, Ordering::Relaxed);
    });
    assert_eq!(most.load(Ordering::SeqCst), 1);
    store.clean_if_due(&pace, now(), &mut |_| Ok(())).unwrap();
    assert_eq!(names(&store.root().join("blobs")).len(), 1);
    let newest = machine.local().releases().unwrap().releases.remove(0);
    assert!(machine.blob(&newest).exists());
}

#[test]
fn changing_the_policy_leaves_the_rest_of_the_file() {
    let machine = Machine::new();
    let store = &machine.store;
    let path = store.root().join("policy.toml");
    let read = || fs::read_to_string(&path).unwrap();
    let same = store.change_settings(|old| Ok(*old)).unwrap();
    assert_eq!(same, Settings::default());
    assert!(!path.exists());

    fs::write(&path, "max_reports = 7\nkeep_days = 3\n").unwrap();
    let new = |old: &Settings| Settings {
        policy: Policy {
            keep_newest: 2,
            ..old.policy
        },
        automatic: true,
    };
    store.change_settings(|old| Ok(new(old))).unwrap();
    assert_eq!(
        read(),
        "keep_newest = 2\nkeep_days = 3\nautomatic = true\nmax_reports = 7\n"
    );
    assert_eq!(names(&store.root().join("tmp")).len(), 0);
    let error =
        |change: &dyn Fn(&Settings) -> Result<Settings>| store.change_settings(change).unwrap_err();
    error(&|_| Err(rampe_core::Error::invalid("no")));
    assert!(read().starts_with("keep_newest = 2\n"));
    // An older Rampe refuses a file with `automatic`, so without it there is no trace of it.
    let off = |old: &Settings| Settings {
        automatic: false,
        ..*old
    };
    store.change_settings(|old| Ok(off(old))).unwrap();
    assert_eq!(read(), "keep_newest = 2\nkeep_days = 3\nmax_reports = 7\n");
    // Also if somebody wrote by hand that it is off, so nothing changes.
    fs::write(&path, "keep_days = 3\nautomatic = false\n").unwrap();
    store.change_settings(|old| Ok(off(old))).unwrap();
    assert_eq!(read(), "keep_days = 3\n");
    fs::write(&path, "keep_newest = 2\nkeep_days = 3\nmax_reports = 7\n").unwrap();
    // Whatever can be said can be read again.
    let most = Settings {
        policy: Policy {
            keep_newest: usize::MAX,
            keep_days: u32::MAX,
            max_total_mb: u64::MAX,
            ..Policy::default()
        },
        automatic: false,
    };
    store.change_settings(|_| Ok(most)).unwrap();
    assert_eq!(Settings::read(store).unwrap(), most);
    store.clean(&most.policy, now(), false).unwrap();

    // What it doesn't understand it doesn't replace.
    for bad in [
        "surprise = 1\n",
        "keep_days = -1\n",
        "keep_days = \"1\"\n",
        "[",
    ] {
        fs::write(&path, bad).unwrap();
        assert_eq!(error(&|old| Ok(new(old))).kind, Kind::Invalid);
        assert_eq!(read(), bad);
    }
}

/// Four releases of an app, oldest first, of which one is kept by its number and none by its age.
fn four(machine: &Machine) -> Vec<Release> {
    let publish = |data: &str| {
        machine.set_data(data);
        machine.publish()
    };
    ["1", "2", "3", "4"].map(publish).into()
}

const HASTY: Pace = Pace {
    interval: Duration::ZERO,
    settle: Duration::ZERO,
};

#[test]
fn work_in_progress_makes_no_release_go() {
    let machine = Machine::new();
    let store = &machine.store;
    let releases = four(&machine);
    set_policy(store, "automatic = true\nmax_total_mb = 2\n");
    // A report on its way or a build being packed, what another cleanup is still deleting, a
    // download under way, and one that was stopped.
    let large = |path: PathBuf| {
        let file = fs::File::create(path).unwrap();
        file.set_len(5_000_000).unwrap();
        file
    };
    let root = store.root();
    fs::create_dir(root.join("tmp/busy")).unwrap();
    let lock = fs::File::create(root.join("tmp/busy/.lock")).unwrap();
    lock.lock().unwrap();
    large(root.join("tmp/busy/body"));
    let download = large(root.join("partial").join("ab".repeat(32)));
    download.lock().unwrap();
    large(root.join("partial").join("cd".repeat(32)));

    let planned = store.clean_by_policy(now(), true).unwrap();
    let mut never = |_: &_| panic!("nothing goes");
    let cleaned = store.clean_if_due(&HASTY, now(), &mut never).unwrap();
    let cleaned = cleaned.unwrap();
    assert_eq!(cleaned.expired().count(), 0, "{:?}", cleaned.releases);
    assert!(!cleaned.over_limit && !planned.over_limit);
    assert_eq!(planned.releases, cleaned.releases);
    assert_eq!(planned.total_before, cleaned.total_before);
    assert!(releases.iter().all(|r| machine.blob(r).exists()));

    // What is there for good counts.
    fs::create_dir_all(root.join("downloads")).unwrap();
    large(root.join("downloads/launcher"));
    let planned = store.clean_by_policy(now(), true).unwrap();
    assert!(planned.over_limit && planned.expired().count() == 3);
}

/// Runs `act` in another thread, which has to wait for the file `lock` of the store. `meanwhile`
/// happens while it does.
fn while_waiting<T: Send>(
    store: &Store,
    lock: &str,
    act: impl FnOnce() -> T + Send,
    meanwhile: impl FnOnce(),
) -> T {
    let path = store.root().join(lock);
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    lock.lock().unwrap();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(act);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!waiting.is_finished());
        meanwhile();
        lock.unlock().unwrap();
        waiting.join().unwrap()
    })
}

#[test]
fn a_policy_that_changes_while_a_cleanup_waits_counts() {
    let machine = Machine::new();
    let store = &machine.store;
    let releases = four(&machine);
    let all_are_here = || releases.iter().all(|r| machine.blob(r).exists());
    let hasty = "automatic = true\nkeep_newest = 1\nkeep_days = 0\n";
    for lock in ["cleanup.lock", "lock"] {
        set_policy(store, hasty);
        let cleaned = while_waiting(
            store,
            lock,
            || store.clean_by_policy(now(), false).unwrap(),
            || set_policy(store, "keep_newest = 100\n"),
        );
        assert_eq!(cleaned.policy.keep_newest, 100);
        assert!(all_are_here(), "{lock}");
    }

    // An automatic one doesn't wait for another, only for the lock of the store.
    let automatic = |pace: Pace, new: &str| {
        let clean = || store.clean_if_due(&pace, now(), &mut |_| Ok(())).unwrap();
        while_waiting(store, "lock", clean, || set_policy(store, new))
    };
    set_policy(store, hasty);
    assert!(automatic(HASTY, &hasty.replace("true", "false")).is_none());
    assert!(all_are_here());
    set_policy(store, hasty);
    let cleaned = automatic(HASTY, &hasty.replace("= 1", "= 100"));
    assert_eq!(cleaned.unwrap().policy.keep_newest, 100);
    assert!(all_are_here());
    // Not even if the new one lets the same go: it has the same time to be put right.
    set_policy(store, hasty);
    let pace = Pace {
        settle: Duration::from_secs(3),
        ..HASTY
    };
    std::thread::sleep(pace.settle);
    assert!(automatic(pace, hasty).is_none());
    assert!(all_are_here());
}

#[test]
fn an_unreadable_record_keeps_the_files_that_it_may_need() {
    let machine = Machine::new();
    let store = &machine.store;
    let [old, pinned] = [machine.publish(), machine.publish()];
    assert_eq!(machine.blob(&old), machine.blob(&pinned));
    machine.set_data("2");
    let other = machine.publish();
    machine.set_data("3");
    machine.publish();
    let name = ReleaseRef::from(&pinned);
    store.set_pinned(&name, true).unwrap();
    set_policy(store, "automatic = true\nkeep_newest = 1\nkeep_days = 0\n");
    // From a Rampe that isn't there yet.
    let known = fs::read_to_string(machine.record(&pinned)).unwrap();
    let mut record: serde_json::Value = serde_json::from_str(&known).unwrap();
    record["format"] = 99.into();
    fs::write(machine.record(&pinned), record.to_string()).unwrap();

    let planned = store.clean_by_policy(now(), true).unwrap();
    let asked = store.clean_by_policy(now(), false).unwrap();
    let mut never = |_: &_| panic!("nothing goes");
    let automatic = store.clean_if_due(&HASTY, now(), &mut never).unwrap();
    for cleaned in [planned, asked, automatic.unwrap()] {
        assert_eq!(cleaned.blocked_by, std::slice::from_ref(&name));
        assert!(cleaned.releases.iter().all(|d| d.keep && d.frees == 0));
        assert_eq!((cleaned.freed(), cleaned.expired().count()), (0, 0));
        let blocked = |d: &Decision| d.detail == Some(Detail::Blocked);
        assert_eq!(cleaned.releases.iter().filter(|d| blocked(d)).count(), 2);
    }
    assert!(machine.blob(&old).exists() && machine.blob(&other).exists());
    assert_eq!(store.last_cleanup().unwrap().expired, 0);
    let usage = store.usage().unwrap();
    assert_eq!(usage.blocked_by, std::slice::from_ref(&name));
    let why = explain_blocked(&usage.blocked_by).unwrap();
    assert!(
        why.contains(&format!("rampe releases remove {name}")),
        "{why}"
    );

    // As soon as it can be read, everything takes its course.
    fs::write(machine.record(&pinned), known).unwrap();
    let cleaned = store.clean_by_policy(now(), false).unwrap();
    assert!(cleaned.blocked_by.is_empty() && !machine.blob(&other).exists());
    assert!(machine.blob(&pinned).exists());
}

#[test]
fn what_somebody_fetched_or_ran_stays_for_a_day() {
    let machine = Machine::new();
    let releases = four(&machine);
    let dir = tempfile::tempdir().unwrap();
    let (store, source) = launcher(dir.path(), &machine);
    let release = |release: &Release| {
        source
            .release(&id("demo"), &release.record().release)
            .unwrap()
    };
    let fetch = |release: &Release| {
        let mut go = |_| ControlFlow::Continue(());
        store.download(&source, release, &Target::current(), &mut go)
    };
    // An old one that somebody wants to try again, and the newest.
    let [old, new] = [release(&releases[0]), release(&releases[3])];
    fetch(&old).unwrap();
    fetch(&new).unwrap();
    // Neither its age, its number nor its size counts.
    set_policy(
        &store,
        "automatic = true\nkeep_newest = 1\nkeep_days = 0\nmax_total_mb = 0\n",
    );
    let is_here = || store.state(&old, &Target::current()) == State::Ready;
    let hours = |hours: i64| now() + minutes(60 * hours);
    for at in [now(), hours(23)] {
        store.clean_if_due(&HASTY, at, &mut |_| Ok(())).unwrap();
        assert!(is_here());
        // One that is asked for does the same, and its dry run says so.
        for dry_run in [true, false] {
            let cleaned = store.clean_by_policy(at, dry_run).unwrap();
            assert_eq!(cleaned.releases[1].detail, Some(Detail::UsedLately));
            assert!(cleaned.releases[1].keep && is_here());
        }
    }
    // Running it begins the day again.
    let lease = store.root().join("releases/lab/demo");
    let lease = lease.join(old.record().release.as_str()).join("lease");
    set_age(&lease, Duration::from_secs(25 * 60 * 60));
    assert!(store.clean_by_policy(now(), true).unwrap().freed() > 0);
    drop(store.prepare(&source, &old, &Target::current()).unwrap());
    assert_eq!(store.clean_by_policy(now(), true).unwrap().freed(), 0);
    // It has a day from its end on, however long it took.
    let build = store.prepare(&source, &old, &Target::current()).unwrap();
    set_age(&lease, Duration::from_secs(25 * 60 * 60));
    drop(build);
    assert_eq!(store.clean_by_policy(now(), true).unwrap().freed(), 0);

    store.clean_by_policy(hours(25), false).unwrap();
    assert!(!is_here());
    // Whoever wants the room now can still remove it.
    store.remove(&ReleaseRef::from(&new)).unwrap();
    assert!(names(&store.root().join("blobs")).is_empty());
}

/// Bytes that don't get smaller when they are packed.
fn noise(seed: u64, length: usize) -> String {
    let mut state = seed + 1;
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        format!("{state:016x}")
    };
    (0..length.div_ceil(16)).map(next).collect()
}

#[test]
fn releases_that_were_tried_push_out_none_that_nobody_tried_yet() {
    let machine = Machine::new();
    let store = &machine.store;
    let releases: Vec<_> = (0..10)
        .map(|seed| {
            machine.set_data(&noise(seed, 200_000));
            machine.publish()
        })
        .collect();
    let packed = fs::metadata(machine.blob(&releases[0])).unwrap().len();
    // Room for six and what else there is.
    let limit = (6 * packed).div_ceil(1_000_000);
    let room = (limit * 1_000_000 / packed) as usize;
    assert!((6..10).contains(&room), "{packed}");
    set_policy(
        store,
        &format!("automatic = true\nkeep_newest = 10\nmax_total_mb = {limit}\n"),
    );
    for release in &releases[..4] {
        let build = store.prepare(&machine.local(), release, &Target::current());
        drop(build.unwrap());
    }
    let here = || -> Vec<bool> { releases.iter().map(|r| machine.blob(r).exists()).collect() };
    let usage = store.usage().unwrap();
    let cleaned = store.clean_if_due(&HASTY, now(), &mut |_| Ok(())).unwrap();
    // Packed and unpacked, the four are more than the limit. The other six fit.
    assert_eq!(here(), [true; 10]);
    let over = cleaned.unwrap().over.unwrap();
    assert!(over.used_lately > 8 * packed && over.by > 0, "{over:?}");
    assert_eq!((over.goes, over.pinned, over.in_use), (0, 0, 0));
    // Whoever only looks hears the same.
    assert_eq!(usage.over.unwrap().used_lately, over.used_lately);
    assert_eq!(usage.over.unwrap().goes, 0);

    // The same if they are pinned instead.
    for release in &releases[..4] {
        store.set_pinned(&ReleaseRef::from(release), true).unwrap();
    }
    let cleaned = store.clean_by_policy(tomorrow(), false).unwrap();
    assert_eq!(here(), [true; 10]);
    assert_eq!(cleaned.over.unwrap().pinned, over.used_lately);
    // A day later without pins the limit counts again, and then nothing is over it.
    for release in &releases[..4] {
        store.set_pinned(&ReleaseRef::from(release), false).unwrap();
        let lease = machine.record(release).with_file_name("lease");
        set_age(&lease, Duration::from_secs(25 * 60 * 60));
    }
    let usage = store.usage().unwrap().over.unwrap();
    let cleaned = store.clean_by_policy(now(), false).unwrap();
    assert_eq!((cleaned.over, cleaned.over_limit), (None, false));
    assert_eq!((usage.goes, usage.used_lately), (cleaned.freed(), 0));
    assert!(here()[4..].iter().all(|here| *here) && !here()[0]);
    assert_eq!(store.usage().unwrap().over, None);
}

#[test]
fn runs_make_no_release_go() {
    let machine = Machine::new();
    let store = &machine.store;
    let releases = four(&machine);
    set_policy(store, "automatic = true\nmax_total_mb = 2\n");
    // One of this computer and a report from another.
    for (run, lock) in [("mine", true), ("theirs", false)] {
        let dir = store.root().join("runs").join(run);
        fs::create_dir(&dir).unwrap();
        if lock {
            fs::write(dir.join("lock"), "").unwrap();
        }
        let video = fs::File::create(dir.join("video")).unwrap();
        video.set_len(5_000_000).unwrap();
    }
    let mut never = |_: &_| panic!("nothing goes");
    let cleaned = store.clean_if_due(&HASTY, now(), &mut never).unwrap();
    assert_eq!(cleaned.unwrap().over, None);
    assert!(releases.iter().all(|r| machine.blob(r).exists()));
    let usage = store.usage().unwrap();
    assert_eq!(usage.over, None);
    // They are shown all the same.
    assert_eq!((usage.runs, usage.reports), (10_000_000, 5_000_000));
    assert!(usage.total > usage.runs);
}

#[test]
fn a_stopped_download_keeps_what_it_has_for_a_day() {
    let machine = Machine::new();
    let release = machine.publish();
    let dir = tempfile::tempdir().unwrap();
    let (store, source) = launcher(dir.path(), &machine);
    let release = source
        .release(&id("demo"), &release.record().release)
        .unwrap();
    let mut stop = |_| ControlFlow::Break(());
    store
        .download(&source, &release, &Target::current(), &mut stop)
        .unwrap_err();
    let partial = || names(&store.root().join("partial")).len();
    set_policy(&store, "automatic = true\n");
    let hours = |hours: i64| now() + minutes(60 * hours);
    for at in [now(), hours(23)] {
        store.clean_if_due(&HASTY, at, &mut |_| Ok(())).unwrap();
        let cleaned = store.clean_by_policy(at, false).unwrap();
        assert_eq!((cleaned.unreferenced, partial()), (0, 1));
    }
    let cleaned = store.clean_by_policy(hours(25), false).unwrap();
    assert!(cleaned.unreferenced > 0 && partial() == 0);
}

#[test]
fn a_policy_that_brings_an_old_time_along_waits_too() {
    let machine = Machine::new();
    let store = &machine.store;
    let pace = Pace::default();
    let path = store.root().join("policy.toml");
    let due = |minutes_from_now| {
        let at = now() + minutes(minutes_from_now);
        store.cleanup_due(&pace, at).unwrap()
    };
    let long = Duration::from_secs(20 * 365 * 86_400);
    let new = machine.project.join("new.toml");
    fs::write(&new, "automatic = true\n").unwrap();
    set_age(&new, long);
    // As `mv` and `cp -p` do it.
    fs::rename(&new, &path).unwrap();
    assert!(!due(0) && !due(9) && due(11));
    // A time that is still to come says nothing about when it was put here either.
    let file = fs::File::options().append(true).open(&path).unwrap();
    file.set_modified(std::time::SystemTime::now() + long)
        .unwrap();
    assert!(!due(0) && !due(9) && due(11));

    // A link that is new, to a file that isn't, and the other way round.
    let pace = Pace {
        settle: Duration::from_millis(500),
        ..pace
    };
    let due = || store.cleanup_due(&pace, now()).unwrap();
    let settle = || std::thread::sleep(pace.settle + Duration::from_millis(50));
    fs::rename(&path, &new).unwrap();
    set_age(&new, long);
    settle();
    std::os::unix::fs::symlink(&new, &path).unwrap();
    assert!(!due());
    settle();
    assert!(due());
    fs::write(&new, "automatic = true\nkeep_newest = 1\n").unwrap();
    set_age(&new, long);
    assert!(!due());
    settle();
    assert!(due());
}

#[test]
fn a_release_whose_files_stay_with_another_does_not_expire_again_and_again() {
    let machine = Machine::new();
    let store = &machine.store;
    let [old, new] = [machine.publish(), machine.publish()];
    assert_eq!(machine.blob(&old), machine.blob(&new));
    set_policy(store, "automatic = true\nkeep_newest = 1\nkeep_days = 0\n");
    let mut never = |_: &_| panic!("nothing goes");
    for _ in 0..2 {
        let cleaned = store.clean_if_due(&HASTY, now(), &mut never).unwrap();
        let cleaned = cleaned.unwrap();
        assert_eq!(cleaned.releases[1].detail, Some(Detail::Shared));
        assert_eq!(store.last_cleanup().unwrap().expired, 0);
    }
    let state = |release: &Release| store.state(release, &Target::current());
    assert_eq!([state(&old), state(&new)], [State::Ready; 2]);
    // Both go with the last that needs the files, and only then.
    machine.set_data("2");
    machine.publish();
    let mut heard = 0;
    let mut hear = |_: &_| {
        heard += 1;
        Ok(())
    };
    store.clean_if_due(&HASTY, now(), &mut hear).unwrap();
    assert_eq!(store.last_cleanup().unwrap().expired, 2);
    store.clean_if_due(&HASTY, now(), &mut hear).unwrap();
    assert_eq!((store.last_cleanup().unwrap().expired, heard), (0, 1));
    assert_eq!([state(&old), state(&new)], [State::Expired; 2]);
}

#[test]
fn a_clock_that_jumps_is_asked_twice() {
    let machine = Machine::new();
    let store = &machine.store;
    let releases = four(&machine);
    let count = || releases.iter().filter(|r| machine.blob(r).exists()).count();
    set_policy(store, "automatic = true\nkeep_newest = 1\n");
    let pace = Pace {
        settle: Duration::from_millis(500),
        ..Pace::default()
    };
    let settle = || std::thread::sleep(pace.settle + Duration::from_millis(50));
    let year = minutes(365 * 24 * 60);
    let clean = |store: &Store, at| store.clean_if_due(&pace, at, &mut |_| Ok(()));
    settle();
    // Before the first cleanup, and after one.
    let error = clean(store, now() + year).unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    assert!(error.message.contains("clock"), "{error}");
    assert!(clean(store, now()).unwrap().is_none());
    settle();
    assert!(clean(store, now()).unwrap().is_some());
    settle();
    assert_eq!(clean(store, now() + year).unwrap_err().kind, Kind::Busy);
    // Also for another process, or after a restart.
    let other = Store::open(store.root()).unwrap();
    assert!(clean(&other, now() + year).unwrap().is_none());
    assert_eq!(count(), 4);
    // Set right again in time, and nothing has happened.
    settle();
    machine.publish();
    assert!(clean(store, now()).unwrap().is_some());
    assert_eq!(count(), 4);

    // Nor is a look by a wrong clock one that the next wrong one can go on from, also if no
    // cleanup was due while it was right.
    settle();
    assert_eq!(clean(store, now() + year).unwrap_err().kind, Kind::Busy);
    assert!(clean(store, now()).unwrap().is_none());
    settle();
    assert!(!store.cleanup_due(&pace, now()).unwrap());
    let other = Store::open(store.root()).unwrap();
    assert_eq!(clean(&other, now() + year).unwrap_err().kind, Kind::Busy);
    assert_eq!(count(), 4);
    // What the last cleanup was is still known.
    assert!(clean(store, now()).unwrap().is_none() && store.last_cleanup().is_some());

    // But a computer that was off for a year isn't blocked, also if nobody stays for long: the
    // one who comes next finds that somebody has looked before.
    let next = Store::open(store.root()).unwrap();
    assert_eq!(clean(&next, now() + year).unwrap_err().kind, Kind::Busy);
    // A look from a time that is still to come was one by a wrong clock, and doesn't count.
    let next = Store::open(store.root()).unwrap();
    let error = clean(&next, now() + year - minutes(5000)).unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    let next = Store::open(store.root()).unwrap();
    assert!(clean(&next, now() + year).unwrap().is_some());
    assert_eq!(count(), 1);
}

#[test]
fn an_unreadable_record_stops_guessing() {
    let machine = Machine::new();
    let release = machine.publish();
    fs::write(machine.record(&release), "garbage").unwrap();
    let cleaned = machine.store.clean(&STRICT, now(), false).unwrap();
    assert_eq!(cleaned.releases[0].reason, Reason::Unreadable);
    assert!(machine.blob(&release).exists());
}

#[test]
fn a_directory_that_is_no_store_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("thesis.txt"), "").unwrap();
    assert_eq!(Store::open(dir.path()).err().unwrap().kind, Kind::Invalid);
    assert_eq!(names(dir.path()), ["thesis.txt"]);

    let newer = tempfile::tempdir().unwrap();
    fs::write(newer.path().join("format"), "2\n").unwrap();
    let error = Store::open(newer.path()).err().unwrap();
    assert!(error.message.contains("Update Rampe"), "{error}");
}

#[test]
fn background_children_do_not_block_the_end() {
    let machine = Machine::new();
    let script = "#!/bin/sh\nsleep 20 &\necho started\n";
    fs::write(machine.project.join("app"), script).unwrap();
    let release = machine.publish();
    let build = machine
        .store
        .prepare(&machine.local(), &release, &Target::current());
    let start = std::time::Instant::now();
    let running = run::start(
        &machine.store,
        build.unwrap(),
        run::Request::default(),
        None,
    );
    let record = running.unwrap().wait(&AtomicBool::new(false)).unwrap();
    assert_eq!(record.outcome, Outcome::Exited { code: 0 });
    assert_eq!(record.output_bytes, 8);
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn measuring_the_store_blocks_nobody_and_reads_runs_once() {
    let machine = Machine::new();
    let releases = [machine.publish(), machine.publish(), machine.publish()];
    let name = ReleaseRef::from(&releases[0]);
    let store = &machine.store;
    let build = store.prepare(&machine.local(), &releases[0], &Target::current());
    let running = run::start(store, build.unwrap(), run::Request::default(), None).unwrap();
    let run = running.wait(&AtomicBool::new(false)).unwrap().run;

    // A run that counts as alive, and whose record can be read exactly once: the second reader
    // would wait for ever.
    let dir = store.run_dir(&run);
    let lock = fs::File::open(dir.join("lock")).unwrap();
    lock.lock().unwrap();
    let record = fs::read(dir.join("run.json")).unwrap();
    fs::remove_file(dir.join("run.json")).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(dir.join("run.json"))
        .status();
    assert!(made.unwrap().success());

    let (send, measured) = std::sync::mpsc::channel();
    let (locked, unlocked) = std::sync::mpsc::channel();
    let root = store.root().to_owned();
    std::thread::spawn(move || {
        let _ = send.send(Store::open(&root).unwrap().usage().unwrap());
    });
    let root = store.root().to_owned();
    std::thread::sleep(Duration::from_millis(300));
    std::thread::spawn(move || {
        let store = Store::open(&root).unwrap();
        store.set_pinned(&name, true).unwrap();
        let _ = locked.send(());
    });
    let soon = Duration::from_secs(10);
    unlocked
        .recv_timeout(soon)
        .expect("the store is locked while it is measured");
    assert!(measured.try_recv().is_err());
    fs::write(dir.join("run.json"), record).unwrap();
    let usage = measured
        .recv_timeout(soon)
        .expect("the record is read more than once");
    let in_use = usage.releases.iter().filter(|r| r.in_use).count();
    assert_eq!((usage.releases.len(), in_use), (3, 1));
}

#[test]
fn a_note_can_be_written_once_the_run_has_ended() {
    let machine = Machine::new();
    let release = machine.publish();
    let source = machine.local();
    let start = |action: &str| {
        let build = machine.store.prepare(&source, &release, &Target::current());
        let request = run::Request {
            action: Some(id(action)),
            ..run::Request::default()
        };
        run::start(&machine.store, build.unwrap(), request, None).unwrap()
    };
    let ended = start("play").wait(&AtomicBool::new(false)).unwrap();
    let note = |text: &str| machine.store.set_note(&ended.run, text);
    let read = || machine.store.run(ended.run.as_str()).unwrap().note;
    note("The path reads well.\n").unwrap();
    assert_eq!(read().as_deref(), Some("The path reads well."));
    assert_eq!(note("bell\u{7}").unwrap_err().kind, Kind::Invalid);
    // No longer than what a build server takes, or its report could never go there.
    let long = "é".repeat(64 * 1024);
    assert_eq!(note(&format!("{long}é")).unwrap_err().kind, Kind::Invalid);
    assert_eq!(read().as_deref(), Some("The path reads well."));
    note(&long).unwrap();
    note(" ").unwrap();
    assert_eq!(read(), None);

    let running = start("wait");
    let run = running.record().run.clone();
    let error = machine.store.set_note(&run, "too early").unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    running.wait(&AtomicBool::new(true)).unwrap();
    machine.store.set_note(&run, "now").unwrap();
    let error = machine.store.set_note(&id("nothing"), "").unwrap_err();
    assert_eq!(error.kind, Kind::NotFound);
}

#[test]
fn the_end_of_a_log() {
    let machine = Machine::new();
    let release = machine.publish();
    let build = machine
        .store
        .prepare(&machine.local(), &release, &Target::current());
    let running = run::start(&machine.store, build.unwrap(), Default::default(), None).unwrap();
    let run = running.wait(&AtomicBool::new(false)).unwrap().run;
    let end = |lines| machine.store.log_end(&run, lines).unwrap();
    assert_eq!(end(1), "variant: none look: none store: none");
    assert_eq!(end(9).lines().count(), 2);
    let log = machine.store.run_dir(&run).join("output.log");
    fs::write(&log, "x\n".repeat(100_000)).unwrap();
    assert_eq!(end(3), "x\nx\nx");
    fs::remove_file(log).unwrap();
    assert_eq!(end(3), "");
}

#[test]
fn every_change_to_the_store_shows() {
    let machine = Machine::new();
    let store = &machine.store;
    let mut last = store.changes().unwrap();
    assert_eq!(last, store.changes().unwrap());
    // Directory times are only as fine as the clock tick of the system.
    let mut changed = |what: &str| {
        let now = store.changes().unwrap();
        assert_ne!(last, now, "{what}");
        last = now;
        std::thread::sleep(Duration::from_millis(20));
    };
    let release = machine.publish();
    changed("published");
    let name = ReleaseRef::from(&release);
    store.set_pinned(&name, true).unwrap();
    changed("pinned");
    store.set_pinned(&name, false).unwrap();
    changed("unpinned");
    let build = store.prepare(&machine.local(), &release, &Target::current());
    changed("prepared");
    let running = run::start(store, build.unwrap(), Default::default(), None).unwrap();
    changed("started");
    let run = running.wait(&AtomicBool::new(false)).unwrap().run;
    changed("ended");
    store.set_note(&run, "fine").unwrap();
    changed("noted");
    fs::write(store.root().join("policy.toml"), "keep_days = 0").unwrap();
    changed("policy");
    let url = "https://lab.example.com".parse().unwrap();
    let linked = Linked::new(id("lab"), url, vec![store.public_key().unwrap()]);
    store.add_source(&linked).unwrap();
    changed("a source");
    let repository = "owner/apps".parse().unwrap();
    let keys = vec![store.public_key().unwrap()];
    let linked = LinkedRepository::new(id("apps"), repository, keys);
    store.add_repository(&linked).unwrap();
    changed("a repository");
    for what in ["a token", "another token"] {
        let token = Token::read(&b"github_pat_TEST"[..]).unwrap();
        store.set_token(&linked, &token).unwrap();
        changed(what);
    }
    store.remove_token(&id("apps")).unwrap();
    changed("no token");
    store.clean(&STRICT, tomorrow(), false).unwrap();
    changed("cleaned");
    store.remove(&name).unwrap();
    changed("removed");
}

/// A launcher that added `machine` as `lab`, fetched its release and played it once.
fn linked_launcher(dir: &Path, machine: &Machine) -> (Store, Linked, ReleaseRef, Id) {
    let release = machine.publish();
    let (store, source) = launcher(dir, machine);
    let linked = store.source(&id("lab")).unwrap();
    let release = source.release(&id("demo"), &release.record().release);
    let release = release.unwrap();
    let build = store.prepare(&source, &release, &Target::current());
    let running = run::start(&store, build.unwrap(), Default::default(), None).unwrap();
    let run = running.wait(&AtomicBool::new(false)).unwrap().run;
    (store, linked, ReleaseRef::from(&release), run)
}

fn playable(store: &Store, source: &str) -> usize {
    let listing = store.trusted(&id(source)).unwrap().releases().unwrap();
    listing.releases.len()
}

/// Others start processes too, and one of them can hold a copy of a lock for an instant.
fn once_free<T>(act: impl Fn() -> Result<T>) -> T {
    for _ in 0..100 {
        match act() {
            Err(e) if e.kind == Kind::Busy => std::thread::sleep(Duration::from_millis(20)),
            other => return other.unwrap(),
        }
    }
    panic!("it stays in use")
}

#[test]
fn a_renamed_source_keeps_its_releases_and_runs() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, release, run) = linked_launcher(dir.path(), &machine);
    let waiting = run::RunRecord::is_waiting;
    assert!(waiting(&store.run(run.as_str()).unwrap()));
    store.set_pinned(&release, true).unwrap();
    // Played when another server had the name.
    let stranger = id("20200101-000000-aaaaaa");
    let mut other = serde_json::to_value(store.run(run.as_str()).unwrap()).unwrap();
    other["run"] = stranger.as_str().into();
    other["key"] = "0".repeat(32).into();
    let other_dir = store.run_dir(&stranger);
    fs::create_dir(&other_dir).unwrap();
    fs::write(other_dir.join("lock"), "").unwrap();
    fs::write(other_dir.join("run.json"), other.to_string()).unwrap();

    let renamed = once_free(|| store.rename_source(&id("lab"), &id("workshop")));
    assert_eq!((&renamed.url, &renamed.keys), (&linked.url, &linked.keys));
    assert_eq!(store.sources().unwrap(), [renamed]);
    assert_eq!(
        (playable(&store, "workshop"), playable(&store, "lab")),
        (1, 0)
    );
    let now_called = ReleaseRef {
        source: id("workshop"),
        ..release.clone()
    };
    assert!(store.is_pinned(&now_called) && !store.is_pinned(&release));
    let moved = store.run(run.as_str()).unwrap();
    assert_eq!(moved.release, now_called);
    assert!(waiting(&moved), "its report still goes");
    let stays = store.run(stranger.as_str()).unwrap();
    assert_eq!(stays.release.source, id("lab"));
    assert!(!store.root().join("rename.json").exists());

    // The old name is free, for a server whose key counts for nothing else.
    let theirs = Machine::new().store.public_key().unwrap();
    let another = Linked {
        keys: vec![theirs],
        ..linked
    };
    store.add_source(&another).unwrap();
    assert_eq!(
        (playable(&store, "workshop"), playable(&store, "lab")),
        (1, 0)
    );
}

#[test]
fn a_source_is_not_renamed_onto_another_or_while_it_is_used() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, release, run) = linked_launcher(dir.path(), &machine);
    let other = Linked {
        name: id("other"),
        ..linked.clone()
    };
    store.add_source(&other).unwrap();
    let fails = |from: &str, to: &str, kind: Kind| {
        let error = store.rename_source(&id(from), &id(to)).unwrap_err();
        assert_eq!(error.kind, kind, "{from} to {to}: {error}");
        assert!(!store.root().join("rename.json").exists());
        assert_eq!(store.sources().unwrap(), [linked.clone(), other.clone()]);
        assert_eq!(store.run(run.as_str()).unwrap().release, release);
        assert_eq!(playable(&store, "lab"), 1);
    };
    fails("lab", "other", Kind::Invalid);
    fails("lab", "lab", Kind::Invalid);
    fails("lab", Store::LOCAL, Kind::Invalid);
    fails(Store::LOCAL, "mine", Kind::NotFound);
    fails("nobody", "mine", Kind::NotFound);
    for bad in ["../lab", "Lab", "", "a b", "lab.toml"] {
        assert!(bad.parse::<Id>().is_err(), "{bad}");
    }
    // What a crash left of a source that was removed must not become trusted by a rename.
    let left = store.root().join("releases/former/demo/r1");
    fs::create_dir_all(&left).unwrap();
    fails("lab", "former", Kind::Invalid);
    assert!(left.exists());

    let source = TrustedSource::new(id("lab"), linked.keys.clone(), offer(&machine));
    let found = source.release(&release.app, &release.release).unwrap();
    let build = store.prepare(&source, &found, &Target::current()).unwrap();
    fails("lab", "mine", Kind::Busy);
    let request = run::Request {
        action: Some(id("wait")),
        ..run::Request::default()
    };
    let running = run::start(&store, build, request, None).unwrap();
    fails("lab", "mine", Kind::Busy);
    running.wait(&AtomicBool::new(true)).unwrap();
    once_free(|| store.rename_source(&id("lab"), &id("mine")));
    // Only empty directories are left of one that was removed properly.
    store.remove_source(&id("other")).unwrap();
    fs::create_dir_all(store.root().join("releases/other/demo")).unwrap();
    once_free(|| store.rename_source(&id("mine"), &id("other")));
    assert_eq!(playable(&store, "other"), 1);
}

#[test]
fn a_rename_that_was_broken_off_is_finished() {
    let machine = Machine::new();
    // After how many of its steps the process died.
    for steps in 0..5 {
        let dir = tempfile::tempdir().unwrap();
        let (store, linked, _, run) = linked_launcher(dir.path(), &machine);
        let root = store.root();
        let journal = r#"{"from": "lab", "to": "workshop"}"#;
        fs::write(root.join("rename.json"), journal).unwrap();
        let moves = [
            ("releases/lab", "releases/workshop"),
            ("sources/lab.toml", "sources/workshop.toml"),
        ];
        for (from, to) in moves.iter().take(steps) {
            fs::rename(root.join(from), root.join(to)).unwrap();
        }
        if steps >= 3 {
            let path = store.run_dir(&run).join("run.json");
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, text.replace("\"lab\"", "\"workshop\"")).unwrap();
        }
        // Somebody takes the new name before anything else is done, or just looks.
        let taken = Linked {
            name: id("workshop"),
            keys: vec![Machine::new().store.public_key().unwrap()],
            ..linked
        };
        let store = match steps % 2 {
            0 => {
                assert_eq!(store.add_source(&taken).unwrap_err().kind, Kind::Invalid);
                store
            }
            _ => Store::open(root).unwrap(),
        };
        assert!(!store.root().join("rename.json").exists(), "{steps}");
        assert_eq!(playable(&store, "workshop"), 1, "{steps}");
        assert_eq!(playable(&store, "lab"), 0, "{steps}");
        assert_eq!(store.sources().unwrap().len(), 1);
        let run = store.run(run.as_str()).unwrap();
        assert_eq!(run.release.source, id("workshop"), "{steps}");
        assert!(run.is_waiting(), "{steps}");
    }
    // One that says nothing stops nobody.
    fs::write(machine.store.root().join("rename.json"), "{}").unwrap();
    let store = Store::open(machine.store.root()).unwrap();
    assert!(!store.root().join("rename.json").exists());
}

/// Whatever the disk does while a process renames and dies, the source has one of its names, and
/// everything of it has the same one.
#[test]
fn a_rename_whose_process_is_killed_is_finished() {
    const CHILD: &str = "RAMPE_TEST_RENAMES_IN";
    let names = || ["lab", "workshop"].map(id);
    if let Some(root) = std::env::var_os(CHILD) {
        let store = Store::open(Path::new(&root)).unwrap();
        loop {
            let [lab, workshop] = names();
            let (from, to) = match store.source(&lab) {
                Ok(_) => (lab, workshop),
                Err(_) => (workshop, lab),
            };
            store.rename_source(&from, &to).unwrap();
        }
    }
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, _, run) = linked_launcher(dir.path(), &machine);
    let demo = SourceChange {
        apps: [(id("demo"), Preparation::All)].into(),
        ..SourceChange::default()
    };
    store.change_source(&linked.name, &demo).unwrap();
    let mut halfway = 0;
    for attempt in 0..300 {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "a_rename_whose_process_is_killed_is_finished"])
            .env(CHILD, store.root())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(30 + attempt * 7 % 50));
        child.kill().unwrap();
        child.wait().unwrap();
        halfway += usize::from(store.root().join("rename.json").exists());

        let store = Store::open(store.root()).unwrap();
        assert!(!store.root().join("rename.json").exists());
        let sources = store.sources().unwrap();
        let [source] = sources.as_slice() else {
            panic!("{sources:?}")
        };
        assert_eq!(source.keys, linked.keys);
        assert_eq!(source.preparing.of(&id("demo")), Preparation::All);
        for name in names() {
            let count = usize::from(name == source.name);
            assert_eq!(playable(&store, name.as_str()), count, "{name}");
            let releases = store.root().join("releases").join(name.as_str());
            assert_eq!(releases.exists(), count == 1, "{name}");
        }
        let run = store.run(run.as_str()).unwrap();
        assert_eq!(run.release.source, source.name);
        assert!(run.is_waiting());
        if halfway == 3 {
            return;
        }
    }
    panic!("it was killed in the middle of only {halfway}");
}

#[test]
fn a_rename_says_what_is_in_its_way() {
    let machine = Machine::new();
    for (path, is_dir) in [
        ("releases/workshop/.DS_Store", false),
        ("releases/workshop/demo/.DS_Store", false),
        ("releases/workshop/demo/not-an-id-", true),
        // Named like a release without being one.
        ("releases/workshop/demo/r1/lease", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, linked, release, run) = linked_launcher(dir.path(), &machine);
        let path = store.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        match is_dir {
            true => fs::create_dir(&path).unwrap(),
            false => fs::write(&path, "").unwrap(),
        }
        let rename = || store.rename_source(&id("lab"), &id("workshop"));
        if is_dir {
            // Nothing in it that could be lost.
            assert_eq!(rename().unwrap().name, id("workshop"));
            assert_eq!(playable(&store, "workshop"), 1);
            continue;
        }
        let error = rename().unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        let is_release = path.ends_with("lease");
        let says = match is_release {
            true => "releases of an earlier source".to_owned(),
            false => path.display().to_string(),
        };
        assert!(error.message.contains(&says), "{error}");
        assert!(path.exists() && !store.root().join("rename.json").exists());
        assert_eq!(store.sources().unwrap(), [linked]);
        assert_eq!(playable(&store, "lab"), 1);
        assert_eq!(store.run(run.as_str()).unwrap().release, release);
        // As somebody would who reads that.
        fs::remove_file(&path).unwrap();
        if is_release {
            fs::remove_dir(path.parent().unwrap()).unwrap();
        }
        rename().unwrap();
        assert_eq!(playable(&store, "workshop"), 1);
    }
}

#[test]
fn a_rename_that_cant_go_on_is_taken_back() {
    let machine = Machine::new();
    let something = |path: PathBuf| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "").unwrap();
    };
    // What appeared in its way after it began, and whether the releases were moved before.
    for (path, was_moved) in [
        ("releases/workshop/.DS_Store", false),
        ("prepare/workshop.toml", false),
        ("prepare/workshop.toml", true),
        ("sources/workshop.toml", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (store, linked, _, run) = linked_launcher(dir.path(), &machine);
        let root = store.root();
        let all = SourceChange {
            new_apps: Some(Preparation::All),
            ..SourceChange::default()
        };
        let linked = store.change_source(&linked.name, &all).unwrap();
        let journal = r#"{"from": "lab", "to": "workshop"}"#;
        fs::write(root.join("rename.json"), journal).unwrap();
        if was_moved {
            let releases = |name: &str| root.join("releases").join(name);
            fs::rename(releases("lab"), releases("workshop")).unwrap();
        }
        something(root.join(path));
        let store = Store::open(root).unwrap();
        let root = store.root();
        assert!(!root.join("rename.json").exists(), "{path}");
        assert!(root.join(path).exists(), "{path}");
        assert_eq!(store.added(&id("lab")).unwrap(), linked, "{path}");
        assert_eq!(playable(&store, "lab"), 1, "{path}");
        let release = store.run(run.as_str()).unwrap().release;
        assert_eq!(release.source, id("lab"), "{path}");
        // Then it is as if nobody had tried.
        let now = store.rename_source(&id("lab"), &id("attic")).unwrap();
        assert_eq!(now.preparing, *linked.preparing(), "{path}");
        assert_eq!(playable(&store, "attic"), 1, "{path}");
    }
}

#[test]
fn a_download_doesnt_bring_an_old_name_back() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, release, _) = linked_launcher(dir.path(), &machine);
    let source = TrustedSource::new(id("lab"), linked.keys.clone(), offer(&machine));
    // Found by somebody who is about to download or play it.
    let found = source.release(&release.app, &release.release).unwrap();
    let here = store.trusted(&id("lab")).unwrap();
    let fails = |why: &str| {
        for source in [&source, &here] {
            let mut on = |_| ControlFlow::Continue(());
            let error = store.download(source, &found, &Target::current(), &mut on);
            assert_eq!(error.unwrap_err().kind, Kind::NotFound, "{why}");
            assert_eq!(prepare_error(&store, source, &found).kind, Kind::NotFound);
        }
    };
    let releases = store.root().join("releases/lab");
    store.rename_source(&id("lab"), &id("attic")).unwrap();
    fails("renamed");
    assert!(!releases.exists());
    let theirs = Machine::new().store.public_key().unwrap();
    add(&store, "lab", vec![theirs]);
    fails("another server");
    assert!(!releases.exists());
    store.remove_source(&id("lab")).unwrap();
    fails("removed");
    // Nothing is in the way of the old name.
    store.rename_source(&id("attic"), &id("lab")).unwrap();
    store.prepare(&source, &found, &Target::current()).unwrap();
}

/// How Rampe read a source before it prepared anything.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct OlderSource {
    url: String,
    keys: Vec<String>,
    #[serde(default)]
    reports: bool,
}

#[test]
fn an_older_rampe_reads_the_sources_whatever_is_prepared() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, ..) = linked_launcher(dir.path(), &machine);
    let path = store.root().join("sources/lab.toml");
    let prepare = store.root().join("prepare/lab.toml");
    // Byte for byte what they write.
    let older = |reports: bool| {
        let key = &linked.keys[0];
        format!("url = \"https://lab.example.com\"\nkeys = [\"{key}\"]\nreports = {reports}\n")
    };
    let check = |reports: bool| {
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, older(reports));
        toml::from_str::<OlderSource>(&text).unwrap();
    };
    check(true);
    let demo = |what| SourceChange {
        apps: [(id("demo"), what)].into(),
        ..SourceChange::default()
    };
    let new_apps = |what| SourceChange {
        new_apps: Some(what),
        ..SourceChange::default()
    };
    let reports = |reports| SourceChange {
        reports: Some(reports),
        ..SourceChange::default()
    };
    use Preparation::{All, Newest, Nothing};
    // What to change, whether reports are sent then, and whether anything is prepared.
    for (change, sends, prepares) in [
        (demo(Newest), true, true),
        (new_apps(All), true, true),
        (reports(false), false, true),
        (demo(All), false, true),
        (demo(Nothing), false, true),
        (new_apps(Nothing), false, false),
        (reports(true), true, false),
        (demo(Newest), true, true),
        (demo(Nothing), true, false),
    ] {
        let now = store.change_source(&id("lab"), &change).unwrap();
        check(sends);
        assert_eq!(prepare.exists(), prepares, "{change:?}");
        assert_eq!(store.added(&id("lab")).unwrap(), now, "{change:?}");
    }
    assert_eq!(store.source(&id("lab")).unwrap(), linked);
    // A comment that somebody wrote stays, as long as the file itself doesn't change.
    let comment = format!("# mine\n{}", older(true));
    fs::write(&path, &comment).unwrap();
    store.change_source(&id("lab"), &demo(All)).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), comment);

    // Versions that were never released wrote it into the source.
    let early = older(false) + "prepare_new_apps = \"newest\"\n\n[prepare]\ndemo = \"nothing\"\n";
    assert!(toml::from_str::<OlderSource>(&early).is_err());
    fs::write(&path, early).unwrap();
    let before = store.source(&id("lab")).unwrap();
    assert_eq!(before.preparing.new_apps, Newest);
    let store = Store::open(store.root()).unwrap();
    check(false);
    assert_eq!(store.source(&id("lab")).unwrap(), before);
    assert_eq!(before.preparing.of(&id("demo")), Nothing);
}

#[test]
fn what_is_prepared_counts_for_one_server() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, ..) = linked_launcher(dir.path(), &machine);
    let all = SourceChange {
        new_apps: Some(Preparation::All),
        ..SourceChange::default()
    };
    store.change_source(&id("lab"), &all).unwrap();
    let prepare = store.root().join("prepare/lab.toml");
    let kept = fs::read_to_string(&prepare).unwrap();
    let path = store.root().join("sources/lab.toml");
    let source = fs::read_to_string(&path).unwrap();

    // An older Rampe gives the name to another server and leaves the file.
    let theirs = Machine::new().store.public_key().unwrap().to_string();
    for (from, to) in [
        (linked.keys[0].to_string(), theirs),
        ("lab.example".to_owned(), "other.example".to_owned()),
    ] {
        fs::write(&path, source.replace(&from, &to)).unwrap();
        let now = store.source(&id("lab")).unwrap();
        assert_eq!(now.preparing, Preparing::default());
    }
    fs::write(&path, &source).unwrap();
    // A file that can't be read prepares nothing, and stops nothing.
    for bad in ["", "new_apps", &kept.replace("\"all\"", "\"some\"")] {
        fs::write(&prepare, bad).unwrap();
        let now = store.source(&id("lab")).unwrap();
        assert_eq!(now.preparing, Preparing::default(), "{bad}");
    }
    // Whoever removes, adds or renames a source leaves no such file behind for the next one.
    fs::write(&prepare, &kept).unwrap();
    store.remove_source(&id("lab")).unwrap();
    assert!(!prepare.exists());
    fs::write(&prepare, &kept).unwrap();
    store.add_source(&linked).unwrap();
    assert!(!prepare.exists());
    let attic = prepare.with_file_name("attic.toml");
    fs::write(&attic, &kept).unwrap();
    let now = store.rename_source(&id("lab"), &id("attic")).unwrap();
    assert_eq!(now.preparing, Preparing::default());
    assert!(!attic.exists());
}

#[test]
fn what_is_prepared_is_kept_with_the_source() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let (store, linked, ..) = linked_launcher(dir.path(), &machine);
    let path = store.root().join("prepare/lab.toml");
    let change = |change: SourceChange| store.change_source(&id("lab"), &change);
    let text = || fs::read_to_string(&path).unwrap();
    assert_eq!(linked.preparing.of(&id("demo")), Preparation::Nothing);

    // Only for apps that appear later.
    let new_apps = SourceChange {
        new_apps: Some(Preparation::All),
        ..SourceChange::default()
    };
    let now = change(new_apps).unwrap();
    assert_eq!(now.preparing().of(&id("demo")), Preparation::Nothing);
    assert_eq!(now.preparing().of(&id("later")), Preparation::All);
    assert_eq!(store.added(&id("lab")).unwrap(), now);

    let demo = SourceChange {
        apps: [(id("demo"), Preparation::Newest)].into(),
        reports: Some(false),
        ..SourceChange::default()
    };
    let now = change(demo).unwrap();
    assert_eq!(now.preparing().of(&id("demo")), Preparation::Newest);
    assert_eq!(now.preparing().new_apps, Preparation::All);
    assert!(!store.source(&id("lab")).unwrap().reports);
    assert!(now.is_same(&linked.into()));

    let before = text();
    let unknown = SourceChange {
        apps: [(id("dmeo"), Preparation::All)].into(),
        ..SourceChange::default()
    };
    assert_eq!(change(unknown).unwrap_err().kind, Kind::NotFound);
    let nobody = store.change_source(&id("nobody"), &SourceChange::default());
    assert_eq!(nobody.unwrap_err().kind, Kind::NotFound);
    assert_eq!(text(), before);
    assert!("some".parse::<Preparation>().is_err());
    let renamed = once_free(|| store.rename_source(&id("lab"), &id("workshop")));
    assert_eq!(renamed.preparing, *now.preparing());
}

/// A launcher that knows everything `machine` published, as `sync` leaves it, and none of the files.
fn synced_launcher(dir: &Path, machine: &Machine) -> Store {
    let store = launcher(dir, machine).0;
    let apps = machine.store.root().join("releases/local/demo");
    for name in names(&apps) {
        let to = store.root().join("releases/lab/demo").join(&name);
        fs::create_dir_all(&to).unwrap();
        for file in ["release.json", "release.sig"] {
            fs::copy(apps.join(&name).join(file), to.join(file)).unwrap();
        }
    }
    store
}

fn want(store: &Store, what: Preparation) {
    let change = SourceChange {
        apps: [(id("demo"), what)].into(),
        ..SourceChange::default()
    };
    store.change_source(&id("lab"), &change).unwrap();
}

/// Nothing waits, and the disk that runs these tests may be as full as it likes.
const CARE: Care = Care {
    cleanup: HASTY,
    margin: Margin {
        bytes: 0,
        percent: 0,
    },
};

/// What `look_ahead` finds, one after the other, as if each was then got or failed.
fn wanted(store: &Store, now: jiff::Timestamp) -> Vec<Id> {
    let mut found: Vec<Id> = Vec::new();
    loop {
        let skip = |r: &ReleaseRef| found.contains(&r.release);
        let ahead = store
            .look_ahead(&Target::current(), &CARE, now, &skip)
            .unwrap();
        match ahead.next {
            Some(release) => found.push(release.record().release.clone()),
            None => return found,
        }
    }
}

#[test]
fn what_is_wanted_ahead_of_time() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let published: Vec<_> = (0..3)
        .map(|n| {
            machine.set_data(&n.to_string());
            machine.publish().record().release.clone()
        })
        .collect();
    let newest_first: Vec<_> = published.iter().rev().cloned().collect();
    let store = synced_launcher(dir.path(), &machine);
    let of = |release: &Id| ReleaseRef {
        source: id("lab"),
        app: id("demo"),
        release: release.clone(),
    };

    // Nobody said anything, so nothing.
    assert_eq!(wanted(&store, now()), Vec::<Id>::new());
    want(&store, Preparation::Newest);
    assert_eq!(wanted(&store, now()), newest_first[..1]);
    want(&store, Preparation::All);
    assert_eq!(wanted(&store, now()), newest_first);

    // Not what the next cleanup would remove again.
    let later = now() + jiff::SignedDuration::from_hours(24 * 15);
    set_policy(&store, "keep_newest = 2\n");
    assert_eq!(wanted(&store, now()), newest_first);
    assert_eq!(wanted(&store, later), newest_first[..2]);
    set_policy(&store, "keep_newest = 0\n");
    assert_eq!(wanted(&store, later), Vec::<Id>::new());
    set_policy(&store, "keep_newest = 0\nautomatic = true\n");
    assert_eq!(wanted(&store, later), newest_first[..1]);

    // What somebody removed stays away, also when its record comes back. The one before it isn't
    // taken instead.
    let removed = store
        .root()
        .join("releases/lab/demo")
        .join(newest_first[0].as_str());
    let bytes = ["release.json", "release.sig"].map(|f| fs::read(removed.join(f)).unwrap());
    store.remove(&of(&newest_first[0])).unwrap();
    fs::create_dir(&removed).unwrap();
    fs::write(removed.join("release.json"), &bytes[0]).unwrap();
    fs::write(removed.join("release.sig"), &bytes[1]).unwrap();
    assert!(store.was_removed(&of(&newest_first[0])));
    assert_eq!(store.release_refs().unwrap().len(), 3);
    assert_eq!(wanted(&store, now()), newest_first[1..]);
    want(&store, Preparation::Newest);
    assert_eq!(wanted(&store, now()), Vec::<Id>::new());
    // That goes with the source when it gets another name, and is forgotten with it.
    store.rename_source(&id("lab"), &id("attic")).unwrap();
    assert_eq!(wanted(&store, now()), Vec::<Id>::new());
    store.remove_source(&id("attic")).unwrap();
    let moved = ReleaseRef {
        source: id("attic"),
        ..of(&newest_first[0])
    };
    assert!(!store.was_removed(&moved));
}

#[test]
fn nothing_is_wanted_that_does_not_count() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let release = machine.publish().record().release.clone();
    let store = synced_launcher(dir.path(), &machine);
    want(&store, Preparation::All);
    let other = |_: &ReleaseRef| false;
    let foreign: Target = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    }
    .parse()
    .unwrap();
    let ahead = store.look_ahead(&foreign, &CARE, now(), &other).unwrap();
    assert!(ahead.next.is_none() && ahead.no_room.is_empty());

    assert_eq!(wanted(&store, now()), std::slice::from_ref(&release));
    let dir = store
        .root()
        .join("releases/lab/demo")
        .join(release.as_str());
    let record = fs::read_to_string(dir.join("release.json")).unwrap();
    fs::write(dir.join("release.json"), record.replace("Demo", "Dome")).unwrap();
    assert_eq!(wanted(&store, now()), Vec::<Id>::new());
}

#[test]
fn nothing_is_wanted_that_goes_over_the_size_limit() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let release = machine.publish().record().release.clone();
    let store = synced_launcher(dir.path(), &machine);
    want(&store, Preparation::Newest);
    set_policy(&store, "max_total_mb = 3\n");
    assert_eq!(wanted(&store, now()), std::slice::from_ref(&release));
    let look = || {
        let any = |_: &ReleaseRef| false;
        let target = Target::current();
        store.look_ahead(&target, &CARE, now(), &any).unwrap()
    };
    // Nothing of this can be cleaned up.
    let other = store.root().join("downloads/other");
    fs::create_dir(store.root().join("downloads")).unwrap();
    fs::write(&other, vec![0; 3_000_000]).unwrap();
    for text in ["max_total_mb = 3\n", "max_total_mb = 3\nautomatic = true\n"] {
        set_policy(&store, text);
        let ahead = look();
        assert!(ahead.next.is_none(), "{text}");
        assert_eq!(ahead.no_room[0].record().release, release);
    }
    fs::remove_file(other).unwrap();
    assert!(look().next.is_some());
    // Runs don't count, as for a cleanup.
    let run = store.root().join("runs/mine");
    fs::create_dir(&run).unwrap();
    fs::write(run.join("video"), vec![0; 3_000_000]).unwrap();
    assert!(look().next.is_some());
}

#[test]
fn nothing_is_wanted_that_fills_the_disk() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    machine.publish();
    let store = synced_launcher(dir.path(), &machine);
    want(&store, Preparation::Newest);
    let target = Target::current();
    let look = |care: &Care| {
        let any = |_: &ReleaseRef| false;
        store.look_ahead(&target, care, now(), &any).unwrap()
    };
    let release = look(&CARE).next.unwrap();
    let payload = &release.record().payloads[0];
    let space = store.space_for(&release, &target, &CARE.margin).unwrap();
    // Packed and unpacked, because both are there at the end.
    assert_eq!(space.needed, payload.size + payload.unpacked_size);
    // The smaller of the two counts.
    for (bytes, percent) in [(1000, 100), (u64::MAX, 0)] {
        let margin = Margin { bytes, percent };
        let with = store.space_for(&release, &target, &margin).unwrap();
        assert_eq!(
            with.needed - space.needed,
            [0, 1000][usize::from(percent > 0)]
        );
    }

    // No disk has all of itself free.
    let full = Care {
        margin: Margin {
            bytes: u64::MAX,
            percent: 100,
        },
        ..CARE
    };
    let ahead = look(&full);
    assert!(ahead.next.is_none() && ahead.no_room.is_empty());
    assert_eq!(ahead.disk_full.len(), 1);
    assert_eq!(ahead.wanted, [ReleaseRef::from(&release)]);
    // It may have got full since somebody looked.
    let go_on = &mut |_| ControlFlow::Continue(());
    let error = store
        .prepare_ahead(&release, &target, &full, now(), go_on)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    assert!(error.message.contains("free space"), "{error}");
    assert!(names(&store.root().join("partial")).is_empty());
}

#[test]
fn room_is_made_only_at_the_cost_of_older_releases() {
    let machine = Machine::new();
    let dir = tempfile::tempdir().unwrap();
    let published = four(&machine);
    let store = synced_launcher(dir.path(), &machine);
    let keys = vec![machine.store.public_key().unwrap()];
    let source = TrustedSource::new(id("lab"), keys, offer(&machine));
    let target = Target::current();
    let releases = published.iter().map(|r| {
        let record = r.record();
        source.release(&record.app.id, &record.release).unwrap()
    });
    let releases: Vec<_> = releases.collect();
    let get = |release: &Release| {
        let go_on = &mut |_| ControlFlow::Continue(());
        store.download(&source, release, &target, go_on).unwrap();
    };
    // What the second newest would leave of 3 MB isn't enough for the newest.
    get(&releases[2]);
    let blob = &releases[2].record().payloads[0].sha256;
    let blob = store.root().join("blobs").join(blob.as_str());
    let file = fs::File::options().append(true).open(blob).unwrap();
    file.set_len(2_999_000).unwrap();
    let look = |care: &Care| {
        let any = |_: &ReleaseRef| false;
        let ahead = store.look_ahead(&target, care, now(), &any).unwrap();
        let names = |r: Release| r.record().release.clone();
        let no_room: Vec<_> = ahead.no_room.into_iter().map(names).collect();
        (ahead.next.map(names), no_room)
    };
    let [oldest, _, used, newest] = &releases[..] else {
        unreachable!()
    };
    let name = |release: &Release| release.record().release.clone();
    want(&store, Preparation::All);
    let nothing = (None, vec![name(newest)]);
    set_policy(&store, "max_total_mb = 3\nautomatic = true\n");
    // Somebody fetched it today.
    assert_eq!(look(&CARE), nothing);
    let lease = store.root().join("releases/lab/demo");
    let lease = lease.join(name(used).as_str()).join("lease");
    let room = (Some(name(newest)), vec![]);
    set_age(&lease, Duration::from_secs(2 * 86_400));
    assert_eq!(look(&CARE), room);
    // What came unasked was never wanted, however new it is.
    set_age(&lease, Duration::ZERO);
    assert_eq!(look(&CARE), nothing);
    fs::write(lease.with_file_name("prepared"), "").unwrap();
    assert_eq!(look(&CARE), room);
    // Not in the first minutes after the policy changed, and not if nobody switched that on.
    let careful = Care {
        cleanup: Pace::default(),
        ..CARE
    };
    assert_eq!(look(&careful), nothing);
    set_policy(&store, "max_total_mb = 3\n");
    assert_eq!(look(&CARE), nothing);
    // An older one never takes the place of a newer one.
    set_policy(&store, "max_total_mb = 3\nautomatic = true\n");
    want(&store, Preparation::All);
    let skip = |r: &ReleaseRef| r.release == name(newest);
    let ahead = store.look_ahead(&target, &CARE, now(), &skip).unwrap();
    assert!(ahead.next.is_none());
    assert_ne!(name(&ahead.no_room[0]), name(oldest));
}
