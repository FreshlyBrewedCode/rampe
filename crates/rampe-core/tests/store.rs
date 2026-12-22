//! The way from a manifest to a running app, and everything that must stop on it.

use std::fs;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use rampe_core::cleanup::{Pace, Policy, Reason, Settings};
use rampe_core::linked::Linked;
use rampe_core::model::{Id, Payload, Target};
use rampe_core::release::{Release, Unverified};
use rampe_core::run::{self, Outcome};
use rampe_core::source::{Directory, Source, TrustedSource};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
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
    (store, TrustedSource::new(id("lab"), keys, source))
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
    fn blob(&self, payload: &Payload, from: u64) -> Result<Box<dyn Read>> {
        Ok(Box::new(self.0.blob(payload, from)?.take(100)))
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

    let planned = store.clean(&STRICT, now(), true).unwrap();
    assert_eq!(planned.releases[0].reason, Reason::Old);
    assert_eq!(store.state(&release, &here), State::Ready);

    let cleaned = store.clean(&STRICT, now(), false).unwrap();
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
        let cleaned = store.clean(&STRICT, now(), false).unwrap();
        assert_eq!(cleaned.releases[0].reason, Reason::InUse);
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
    // The other tests start processes too, and one of them can hold a copy of the lock for an
    // instant. So it may take more than one look.
    let gone = || {
        let cleaned = store.clean(&STRICT, now(), false).unwrap();
        cleaned.releases[0].reason == Reason::Old
    };
    assert!((0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        gone()
    }));
    assert_eq!(store.runs().unwrap().len(), 1);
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
    // One download was broken off, another one is under way.
    fs::write(root.join("partial").join("cd".repeat(32)), "broken").unwrap();
    let busy = root.join("partial").join("ef".repeat(32));
    let writer = fs::File::create(&busy).unwrap();
    writer.lock().unwrap();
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

/// Makes `policy.toml` as old as if it had been written long ago.
fn write_settled(store: &Store, text: &str) {
    let path = store.root().join("policy.toml");
    fs::write(&path, text).unwrap();
    let file = fs::File::options().append(true).open(&path).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(86_400);
    file.set_modified(long_ago).unwrap();
}

#[test]
fn an_automatic_cleanup_is_due_when_something_came_in_or_time_has_passed() {
    let machine = Machine::new();
    let store = &machine.store;
    let pace = Pace::default();
    let after = |minutes: i64| now() + jiff::SignedDuration::from_mins(minutes);
    let due = |at| store.cleanup_due(&pace, at).unwrap();
    machine.publish();
    // Nobody asked for it, whatever else the policy says.
    assert!(!due(now()));
    write_settled(store, "keep_newest = 1\nkeep_days = 0\n");
    assert!(!due(now()));

    // Just written, so there is time to put a wrong number right.
    let on = "automatic = true\nkeep_newest = 1\nkeep_days = 0\n";
    fs::write(store.root().join("policy.toml"), on).unwrap();
    assert!(!due(now()) && !due(after(9)));
    assert!(due(after(11)));
    write_settled(store, on);
    assert!(due(now()));
    // Asking changes nothing, and a dry run is no cleanup.
    store.clean(&STRICT, now(), true).unwrap();
    assert!(due(now()));
    assert_eq!(store.last_cleanup(), None);

    let mut nothing = |_: &_| panic!("nothing goes");
    let cleaned = store.clean_if_due(&pace, now(), &mut nothing).unwrap();
    assert_eq!(cleaned.unwrap().freed(), 0);
    let last = store.last_cleanup().unwrap();
    assert!(last.automatic && last.expired == 0 && last.freed == 0);
    assert!(!due(now()) && !due(after(59)) && due(after(61)));
    // The clock was wrong then.
    assert!(due(after(-61)));

    machine.set_data("2");
    machine.publish();
    assert!(due(now()));
    let mut planned = None;
    let mut hear = |cleaned: &rampe_core::cleanup::Cleaned| {
        planned = Some(cleaned.expired().count());
        Ok(())
    };
    let cleaned = store.clean_if_due(&pace, now(), &mut hear).unwrap();
    let cleaned = cleaned.unwrap();
    assert_eq!((planned, cleaned.expired().count()), (Some(1), 1));
    let last = store.last_cleanup().unwrap();
    assert_eq!((last.expired, last.freed), (1, cleaned.freed()));
    assert!(last.freed > 0 && !due(now()));
    // The same files again, in a new release.
    machine.publish();
    assert!(due(now()));
    // One that somebody asked for counts too.
    store
        .clean(&Policy::read(store).unwrap(), now(), false)
        .unwrap();
    assert!(!store.last_cleanup().unwrap().automatic && !due(now()));

    // What can't be read is as good as none.
    fs::write(store.root().join("cleanup.json"), "{").unwrap();
    assert!(due(now()));
    write_settled(store, "automatic = 1\n");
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
    write_settled(
        store,
        "automatic = true\nkeep_newest = 0\nkeep_days = 0\nmax_total_mb = 0\n",
    );

    // Whoever writes it down can't, so nothing goes.
    let mut refuse = |_: &_| Err(rampe_core::Error::invalid("the log is full"));
    let error = store.clean_if_due(&Pace::default(), now(), &mut refuse);
    assert!(error.unwrap_err().message.contains("the log is full"));
    assert!(machine.blob(&old).exists() && store.last_cleanup().is_none());

    let cleaned = store.clean_if_due(&Pace::default(), now(), &mut |_| Ok(()));
    let cleaned = cleaned.unwrap().unwrap();
    assert_eq!(cleaned.releases[0].reason, Reason::Newest);
    assert!(!machine.blob(&old).exists() && machine.blob(&new).exists());
    // Who asks for it gets what the policy says.
    store
        .clean(&Policy::read(store).unwrap(), now(), false)
        .unwrap();
    assert!(!machine.blob(&new).exists());
}

#[test]
fn never_two_cleanups_at_once() {
    let machine = Machine::new();
    let store = &machine.store;
    write_settled(store, "automatic = true\nkeep_newest = 1\nkeep_days = 0\n");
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
    let linked = Linked {
        name: id("lab"),
        url: "https://lab.example.com".parse().unwrap(),
        keys: vec![store.public_key().unwrap()],
        reports: true,
    };
    store.add_source(&linked).unwrap();
    changed("a source");
    store.clean(&STRICT, now(), false).unwrap();
    changed("cleaned");
    store.remove(&name).unwrap();
    changed("removed");
}
