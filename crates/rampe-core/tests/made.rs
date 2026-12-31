//! Building releases from their source on this computer: who may, what is started, what a build can
//! do to Rampe, and when what it made goes.

use std::collections::BTreeSet;
use std::fs;
use std::ops::ControlFlow;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rampe_core::ahead::Care;
use rampe_core::cleanup::Policy;
use rampe_core::linked::{Linked, Preparation, SourceChange};
use rampe_core::login::SearchPath;
use rampe_core::made::{LocalBuild, Making};
use rampe_core::model::{Id, Target};
use rampe_core::release::Release;
use rampe_core::report::Sending;
use rampe_core::repositories::LinkedRepository;
use rampe_core::run::{self, Limits, MadeHere, Outcome, Request, RunRecord};
use rampe_core::source::{Directory, TrustedSource};
use rampe_core::store::{ReleaseRef, State, Store};
use rampe_core::{Kind, Result, publish};

#[path = "common/alone.rs"]
mod alone;

const URL: &str = "https://lab.example.com";

/// Leaves a mark where the test looks, says what it got, and makes the app.
const BUILD: &str = "\
echo built >> \"$MARK\"
echo \"arguments: $*\"
env | grep ^RAMPE_ | sort
echo \"ceiling: $GIT_CEILING_DIRECTORIES\"
if read line; then echo \"input: $line\"; else echo no input; fi
mkdir -p out && cp app.sh out/app && chmod +x out/app
";

const APP: &str = "\
#!/bin/sh
echo started >> \"$MARK\"
echo \"arguments: $*\"
echo \"look: $LOOK\"
env | grep ^RAMPE_ | sed 's/=.*//' | sort
echo mine > \"$RAMPE_RUN_DIR/file\"
exit ${CODE-0}
";

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

fn here() -> Target {
    Target::current()
}

fn other() -> &'static str {
    let mut known = Target::KNOWN.into_iter();
    known.find(|t| *t != here().as_str()).unwrap()
}

/// A computer that publishes, and one that has its releases from `lab` with their source. Both in
/// a directory whose name is like that of a Mac.
struct Scene {
    dir: tempfile::TempDir,
    publisher: Store,
    store: Store,
    linked: Linked,
}

impl Scene {
    fn new() -> Self {
        alone::without_own_git_settings();
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("Application Support \u{fc}\u{65e5}");
        let publisher = Store::open(&base.join("publisher")).unwrap();
        publisher.create_key().unwrap();
        let store = Store::open(&base.join("my store")).unwrap();
        let keys = vec![publisher.public_key().unwrap()];
        let linked = Linked::new(id("lab"), URL.parse().unwrap(), keys);
        store.add_source(&linked).unwrap();
        let scene = Scene {
            dir,
            publisher,
            store,
            linked,
        };
        scene.write("app.sh", APP);
        scene.write("build.sh", BUILD);
        scene.write(".gitignore", "out/\n");
        let project = scene.path("project");
        let git = Command::new("git")
            .args(["init", "--quiet"])
            .current_dir(project)
            .status();
        assert!(git.unwrap().success());
        scene
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path("project").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Everything that has run so far, of a release that writes it down.
    fn marks(&self) -> Vec<String> {
        let marks = fs::read_to_string(self.path("mark")).unwrap_or_default();
        marks.lines().map(str::to_owned).collect()
    }

    /// Publishes for `target` and syncs. The source is on both computers.
    fn publish_for(&self, target: &str, says: &str) -> Release {
        self.publish_app("demo", target, says)
    }

    fn publish_app(&self, app: &str, target: &str, says: &str) -> Release {
        let mark = self.path("mark");
        let script = APP.replace("$MARK", mark.to_str().unwrap());
        self.write("app.sh", &script);
        let build = fs::read_to_string(self.path("project/build.sh")).unwrap();
        self.write("build.sh", &build.replace("$MARK", mark.to_str().unwrap()));
        let manifest = |app: &str| {
            format!(
                "[app]\nid = \"{app}\"\nname = \"Demo\"\n\
             [build.{target}]\ncommand = [\"sh\", \"-c\", \"mkdir -p out; cp app.sh out/app; chmod +x out/app\"]\noutput = \"out\"\n\
             [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\", \"play it\"]\n\
             [[action]]\nid = \"test\"\nlabel = \"Test\"\nrun.{target}.command = [\"app\", \"test\"]\n\
             [[variant]]\nid = \"loud\"\nlabel = \"Loud\"\nargs = [\"--very\", \"loud one\"]\nenv = {{ LOOK = \"loud\" }}\n\
             [source]\n{says}\n"
            )
        };
        // Two at the top of one repository, so the source of both apps is the same.
        for name in ["demo", "chess"] {
            self.write(&format!("{name}.toml"), &manifest(name));
        }
        let project = self.path("project");
        let git = Command::new("git")
            .args(["add", "-A"])
            .current_dir(&project)
            .status();
        assert!(git.unwrap().success());
        let plan = publish::plan(publish::Request {
            manifest: project.join(format!("{app}.toml")),
            title: Some("Demo".into()),
            ..publish::Request::default()
        });
        let release = publish::publish(&self.publisher, &plan.unwrap(), &mut |_| {}).unwrap();
        let source = self.online();
        let release = source.release(&id(app), &release.record().release).unwrap();
        let go_on = &mut |_| ControlFlow::Continue(());
        self.store
            .download_source(&source, &release, go_on)
            .unwrap();
        self.known(&release)
    }

    fn publish(&self) -> Release {
        self.publish_for(other(), GOOD)
    }

    fn publish_build(&self, build: &str) -> Release {
        self.write("build.sh", build);
        self.publish()
    }

    fn online(&self) -> TrustedSource {
        let directory = Directory::new(self.publisher.root(), id(Store::LOCAL));
        TrustedSource::new(id("lab"), self.linked.keys.clone(), directory)
    }

    fn offered(&self, release: &Id) -> Release {
        self.online().release(&id("demo"), release).unwrap()
    }

    fn source(&self) -> TrustedSource {
        self.store.trusted(&id("lab")).unwrap()
    }

    fn known(&self, release: &Release) -> Release {
        let record = release.record();
        self.source()
            .release(&record.app.id, &record.release)
            .unwrap()
    }

    fn allow(&self) {
        allow(&self.store, "lab");
    }

    fn making(&self, release: &Release, again: bool) -> Result<Option<Making>> {
        let store = &self.store;
        store.start_making(&self.source(), release, &here(), again, &|| true)
    }

    fn build(&self, release: &Release) -> Result<RunRecord> {
        let making = self.making(release, true)?.unwrap();
        finish(&self.store, making)
    }

    fn local(&self, release: &Release) -> Result<LocalBuild> {
        self.store.local_build(&self.source(), release, &here())
    }

    fn run(&self, release: &Release) -> Result<RunRecord> {
        start(&self.store, self.local(release)?)
    }

    fn state(&self, release: &Release) -> State {
        self.store.state(release, &here())
    }

    fn made(&self) -> Vec<PathBuf> {
        made(&self.store)
    }

    fn log(&self, run: &RunRecord) -> String {
        fs::read_to_string(self.store.run_dir(&run.run).join("output.log")).unwrap()
    }

    fn permission(&self, name: &str) -> PathBuf {
        self.store
            .root()
            .join("building")
            .join(format!("{name}.toml"))
    }
}

const GOOD: &str = "needs = \"a shell\"\nbuild = [\"sh\", \"build.sh\", \"one two\"]\nrun.play = [\"out/app\", \"play it\"]\nrun.test = [\"sh\", \"app.sh\", \"test\"]";

fn allow(store: &Store, name: &str) {
    let question = store.building_question(&id(name)).unwrap();
    assert!(store.allow_building(&question).unwrap());
    assert!(store.allows_building(&id(name)));
}

fn made(store: &Store) -> Vec<PathBuf> {
    let entries = fs::read_dir(store.root().join("made-here"));
    let entries = entries.into_iter().flatten();
    entries.map(|entry| entry.unwrap().path()).collect()
}

fn finish(store: &Store, making: Making) -> Result<RunRecord> {
    let running = run::build(store, making, false, Limits::default(), None)?;
    running.unwrap().wait(&AtomicBool::new(false))
}

fn start(store: &Store, build: LocalBuild) -> Result<RunRecord> {
    let running = run::start_local(store, build, Request::default(), None)?;
    running.wait(&AtomicBool::new(false))
}

/// Tries again while something is in use. Another test that starts a program at this moment has a
/// copy of every lock for as long as that takes.
fn once_free<T>(act: impl Fn() -> Result<T>) -> T {
    for _ in 0..200 {
        match act() {
            Err(e) if e.kind == Kind::Busy => std::thread::sleep(Duration::from_millis(20)),
            other => return other.unwrap(),
        }
    }
    panic!("it stays in use")
}

#[track_caller]
fn refused<T>(result: Result<T>, kind: Kind, part: &str) {
    let error = result.map(|_| ()).unwrap_err();
    assert_eq!(error.kind, kind, "{error}");
    assert!(error.message.contains(part), "{part}: {error}");
}

#[test]
fn a_release_is_built_from_its_source_and_starts() {
    let scene = Scene::new();
    let release = scene.publish();
    assert_eq!(scene.state(&release), State::BuildingNotAllowed);
    let before = scene.store.changes().unwrap();
    scene.allow();
    let allowed = scene.store.changes().unwrap();
    assert_ne!(before, allowed);
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    refused(
        scene.local(&release),
        Kind::Unavailable,
        "`rampe build lab/",
    );

    let built = scene.build(&release).unwrap();
    assert_ne!(allowed, scene.store.changes().unwrap());
    assert_eq!(scene.state(&release), State::BuiltHere);
    assert_eq!(built.made_here, Some(MadeHere::Build));
    assert_eq!((built.action.as_str(), &built.variant), ("build", &None));
    assert!(built.outcome.is_success());
    assert_eq!(built.report, Sending::Off, "it stays here");
    let dir = scene.made().remove(0);
    let name = format!("demo/{}", release.record().release);
    let log = scene.log(&built);
    let (first, rest) = log.split_once('\n').unwrap();
    assert!(
        first.starts_with("[rampe: this is a build of demo/") && first.contains(&name),
        "{log}"
    );
    let expected = format!(
        "arguments: one two\nRAMPE_APP=demo\nceiling: {}\nno input\n",
        dir.display()
    );
    assert_eq!(rest, expected);
    assert_eq!(built.output_bytes, expected.len() as u64);

    let run = scene.run(&release).unwrap();
    assert_eq!(run.made_here, Some(MadeHere::Run));
    assert_eq!(run.action.as_str(), "play");
    assert_eq!(run.report, Sending::Unsent);
    assert!(
        scene
            .log(&run)
            .starts_with("[rampe: this ran what was built")
    );
    assert_eq!(scene.marks(), ["built", "started"]);
    // It is in the record of the run, and in no other.
    let read = scene.store.run(run.run.as_str()).unwrap();
    assert_eq!(read.made_here, Some(MadeHere::Run));
    let json = fs::read_to_string(scene.store.run_dir(&built.run).join("run.json")).unwrap();
    assert!(json.contains("\"made_here\": \"build\""), "{json}");

    // Once is enough, unless somebody wants it again.
    assert!(scene.making(&release, false).unwrap().is_none());
    once_free(|| scene.build(&release));
    assert_eq!(scene.marks(), ["built", "started", "built"]);
    assert_eq!(scene.made(), [dir], "it is in the same place");
}

#[test]
fn a_run_gets_the_same_as_from_a_published_build() {
    let scene = Scene::new();
    let published = scene.publish_for(here().as_str(), GOOD);
    let source = scene.publish();
    scene.allow();
    scene.build(&source).unwrap();
    let request = |action: Option<&str>| Request {
        action: action.map(id),
        variant: Some(id("loud")),
        args: vec![
            "".into(),
            "a  b".into(),
            "$HOME;\n'".into(),
            "--x=\u{fc}".into(),
        ],
        ..Request::default()
    };
    let stop = AtomicBool::new(false);
    for action in [None, Some("test")] {
        let online = scene.online();
        let offered = scene.offered(&published.record().release);
        let build = scene.store.prepare(&online, &offered, &here()).unwrap();
        let normal = run::start(&scene.store, build, request(action), None).unwrap();
        let normal = normal.wait(&stop).unwrap();
        let local = scene.local(&source).unwrap();
        let local = run::start_local(&scene.store, local, request(action), None).unwrap();
        let local = local.wait(&stop).unwrap();
        assert_eq!(normal.made_here, None);
        let json = fs::read_to_string(scene.store.run_dir(&normal.run).join("run.json"));
        assert!(!json.unwrap().contains("made_here"));
        let log = scene.log(&local);
        let (_, rest) = log.split_once('\n').unwrap();
        assert_eq!(rest, scene.log(&normal));
        let what = action.unwrap_or("play it");
        let arguments = format!("arguments: {what} --very loud one  a  b $HOME;\n' --x=\u{fc}\n");
        assert!(rest.starts_with(&arguments), "{rest}");
        assert!(rest.contains("look: loud\n") && rest.contains("RAMPE_VARIANT\n"));
        assert_eq!(
            (&local.args, &local.variant, &local.files, &local.report),
            (&normal.args, &normal.variant, &normal.files, &normal.report)
        );
        assert_eq!(local.output_bytes, normal.output_bytes);
    }
    // What is wrong with a request is the same too.
    let bad = |change: fn(&mut Request)| {
        let mut request = Request::default();
        change(&mut request);
        run::start_local(&scene.store, scene.local(&source).unwrap(), request, None)
    };
    refused(
        bad(|r| r.action = Some(id("nope"))),
        Kind::NotFound,
        "it has play, test",
    );
    refused(
        bad(|r| r.variant = Some(id("nope"))),
        Kind::NotFound,
        "it has loud",
    );
    refused(bad(|r| r.args = vec!["\0".into()]), Kind::Invalid, "NUL");
}

/// A program that a Mac opened from the Finder doesn't have the `PATH` of its person's terminal.
#[test]
fn a_build_and_what_it_made_find_what_the_login_shell_finds() {
    let scene = Scene::new();
    let script = |name: &str, text: &str| {
        let path = scene.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let tool = "echo \"tool: $* $PATH\"";
    script("my tools/rampe-test-tool", tool);
    // Something of the same name that a release brings is nobody's tool.
    let bad = format!(
        "#!/bin/sh\necho bad >> '{}'\n",
        scene.path("mark").display()
    );
    scene.write("bin/rampe-test-tool", &bad);
    let says = "needs = \"a tool\"\nbuild = [\"rampe-test-tool\", \"build\"]\nrun.play = [\"rampe-test-tool\", \"play\"]\nrun.test = [\"nowhere-at-all\"]";
    let release = scene.publish_for(other(), says);
    scene.allow();
    let making = || once_free(|| scene.making(&release, true)).unwrap();
    // Nothing without it.
    refused(
        finish(&scene.store, making()),
        Kind::BuildFailed,
        "there is no program `rampe-test-tool`",
    );

    let tools = scene.path("my tools");
    let path = format!("{}:bin:.:/usr/bin:/bin", tools.display());
    let shell = script("zsh", &format!("PATH='{path}'; echo Welcome; eval \"$3\""));
    let path = SearchPath::from_shell(&shell, &|| true);
    let built = finish(&scene.store, making().looking_in(path.clone())).unwrap();
    assert!(built.outcome.is_success());
    let local = || scene.local(&release).unwrap().looking_in(path.clone());
    let run = start(&scene.store, local()).unwrap();
    let dirs = format!("{}:/usr/bin:/bin", tools.display());
    for (run, does) in [(built, "build"), (run, "play")] {
        let log = scene.log(&run);
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 3, "{log}");
        let said = format!(
            "[rampe: PATH=\"{dirs}\", from the login shell {}, without what is no absolute path in it]",
            shell.display()
        );
        assert_eq!(lines[1], said);
        // It has it too, for what it starts itself.
        assert_eq!(lines[2], format!("tool: {does} {dirs}"));
        // What Rampe wrote is no output.
        assert_eq!(run.output_bytes, lines[2].len() as u64 + 1);
    }
    assert!(scene.marks().is_empty());
    let request = Request {
        action: Some(id("test")),
        ..Request::default()
    };
    let missing = run::start_local(&scene.store, local(), request, None);
    refused(missing, Kind::Unavailable, "nowhere-at-all");
}

/// What can happen to the permission or the source of a release, and what is said then.
type Loss = (&'static str, fn(&Scene), Kind);

const LOSSES: [Loss; 9] = [
    (
        "taken back",
        |s| assert!(s.store.forbid_building(&id("lab")).unwrap()),
        Kind::Unavailable,
    ),
    (
        "unreadable",
        |s| fs::write(s.permission("lab"), "keys =").unwrap(),
        Kind::Unavailable,
    ),
    (
        "from a newer Rampe that limits it",
        |s| {
            let text = fs::read_to_string(s.permission("lab")).unwrap();
            fs::write(s.permission("lab"), format!("only = \"demo\"\n{text}")).unwrap();
        },
        Kind::Unavailable,
    ),
    (
        "of another key",
        |s| {
            let text = fs::read_to_string(s.permission("lab")).unwrap();
            let changed = text.replace(&s.linked.keys[0].to_string(), &stranger());
            fs::write(s.permission("lab"), changed).unwrap();
        },
        Kind::Unavailable,
    ),
    (
        "the name of a server with the same key now, by an older Rampe",
        |s| {
            older_gives_name(
                s,
                "https://other.example.com",
                &s.linked.keys[0].to_string(),
            )
        },
        Kind::Unavailable,
    ),
    (
        "the name of a server with another key now, by an older Rampe",
        |s| older_gives_name(s, URL, &stranger()),
        Kind::NotFound,
    ),
    (
        "the name of a repository with the same key now",
        |s| {
            fs::remove_file(s.store.root().join("sources/lab.toml")).unwrap();
            let text = format!(
                "repository = \"owner/apps\"\napi = \"{URL}\"\nkeys = [\"{}\"]\n",
                s.linked.keys[0]
            );
            fs::create_dir_all(s.store.root().join("github")).unwrap();
            fs::write(s.store.root().join("github/lab.toml"), text).unwrap();
        },
        Kind::NotFound,
    ),
    (
        "renamed by hand",
        |s| {
            let sources = s.store.root().join("sources");
            fs::rename(sources.join("lab.toml"), sources.join("attic.toml")).unwrap();
        },
        Kind::NotFound,
    ),
    (
        "removed by an older Rampe",
        |s| fs::remove_file(s.store.root().join("sources/lab.toml")).unwrap(),
        Kind::NotFound,
    ),
];

fn stranger() -> String {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("store")).unwrap();
    store.create_key().unwrap().to_string()
}

/// It knows nothing of `building/`, and leaves it as it is.
fn older_gives_name(scene: &Scene, url: &str, key: &str) {
    let text = format!("url = \"{url}\"\nkeys = [\"{key}\"]\nreports = true\n");
    fs::write(scene.store.root().join("sources/lab.toml"), text).unwrap();
}

#[test]
fn nothing_is_built_or_started_without_the_permission_of_that_moment() {
    for (what, lose, kind) in LOSSES {
        println!("{what}");
        let scene = Scene::new();
        let release = scene.publish();
        let source = scene.source();
        // Somebody has the types that say that it was allowed, and it is lost after that.
        scene.allow();
        let making = scene.making(&release, false).unwrap().unwrap();
        let question = scene.store.building_question(&id("lab")).unwrap();
        lose(&scene);
        assert_ne!(scene.state(&release), State::NeedsBuilding, "{what}");
        assert_ne!(scene.state(&release), State::BuiltHere, "{what}");
        refused(finish(&scene.store, making), kind, "lab");
        assert!(scene.made().is_empty(), "{what}");
        let store = &scene.store;
        let go_on = || true;
        refused(store.check_making(&source, &release, &here()), kind, "lab");
        let started = store.start_making(&source, &release, &here(), false, &go_on);
        refused(started, kind, "lab");
        assert!(
            scene.made().is_empty() && scene.marks().is_empty(),
            "{what}"
        );
        assert!(store.runs().unwrap().is_empty(), "{what}");
        // Who agreed to it for the source as it was has agreed to nothing else.
        if store.building_question(&id("lab")).is_err() || what.contains("the name of") {
            refused(store.allow_building(&question), Kind::NotFound, "lab");
        }

        let scene = Scene::new();
        let release = scene.publish();
        let source = scene.source();
        scene.allow();
        scene.build(&release).unwrap();
        let local = scene.local(&release).unwrap();
        lose(&scene);
        assert_ne!(scene.state(&release), State::BuiltHere, "{what}");
        let store = &scene.store;
        refused(start(store, local), kind, "lab");
        refused(store.local_build(&source, &release, &here()), kind, "lab");
        let again = store.start_making(&source, &release, &here(), true, &go_on);
        refused(again, kind, "lab");
        assert_eq!(scene.marks(), ["built"], "{what}");
        assert_eq!(store.runs().unwrap().len(), 1, "{what}");
        assert_eq!(scene.made().len(), 1, "it can be allowed again");
    }
}

#[test]
fn what_was_built_starts_again_when_it_is_allowed_again() {
    let scene = Scene::new();
    let release = scene.publish();
    scene.allow();
    scene.build(&release).unwrap();
    assert!(scene.store.forbid_building(&id("lab")).unwrap());
    assert!(!scene.store.forbid_building(&id("lab")).unwrap());
    assert!(!scene.permission("lab").exists());
    assert_eq!(scene.state(&release), State::BuildingNotAllowed);
    refused(
        scene.store.prepare(&scene.source(), &release, &here()),
        Kind::Unavailable,
        "`rampe source set lab --build on`",
    );
    scene.allow();
    assert_eq!(scene.state(&release), State::BuiltHere);
    scene.run(&release).unwrap();
}

#[test]
fn a_release_of_another_source_is_not_vouched_for() {
    let scene = Scene::new();
    let release = scene.publish();
    scene.allow();
    let store = &scene.store;
    // The same place with the same key, and a permission of its own.
    let again = Linked::new(id("again"), URL.parse().unwrap(), scene.linked.keys.clone());
    store.add_source(&again).unwrap();
    assert!(!store.allows_building(&id("again")));
    allow(store, "again");
    let source = store.trusted(&id("again")).unwrap();
    let go_on = || true;
    for source in [
        &source,
        &scene.publisher.trusted(&id(Store::LOCAL)).unwrap(),
    ] {
        let made = store.start_making(source, &release, &here(), false, &go_on);
        refused(made, Kind::Refused, "is not from the source");
        let local = store.local_build(source, &release, &here());
        refused(local, Kind::Refused, "is not from the source");
    }
    // The name and the permission are those of a source with another key now. A release that
    // somebody still holds from before is none of its releases.
    older_gives_name(&scene, URL, &stranger());
    let question = store.building_question(&id("lab")).unwrap();
    store.allow_building(&question).unwrap();
    let source = store.trusted(&id("lab")).unwrap();
    let made = store.start_making(&source, &release, &here(), false, &go_on);
    refused(made, Kind::Refused, "is not from the source");
    refused(
        store.check_making(&source, &release, &here()),
        Kind::Refused,
        "is not from the source",
    );
    assert!(scene.made().is_empty() && scene.marks().is_empty());
}

#[test]
fn a_permission_is_for_one_source_and_says_which() {
    let scene = Scene::new();
    let store = &scene.store;
    let lab = id("lab");
    let question = store.building_question(&lab).unwrap();
    let paragraphs = [
        "This lets Rampe build releases of `lab` on this computer and start what was built. Both run programs from the release, and programs that are on this computer already, with all your rights: they can read, change and send anything that you can.",
        "Rampe makes sure that this happens only for `lab`, only with source that is signed with its key, and only when you ask for it or something that acts for you does. It doesn't check what these programs do, and it doesn't hold them back.",
        "Taking this back stops new builds and starts. It doesn't end what is running, and it doesn't undo what ran.",
        "If a build fails, what it printed goes back to `lab`. That often has paths of this computer in it, and can have more.",
    ];
    assert_eq!(question.text(), paragraphs.join("\n"));
    // The last one only where it is true.
    let quiet = question.clone().with_reports(false).text();
    assert_eq!(quiet, paragraphs[..3].join("\n"));
    let off = |reports| SourceChange {
        reports: Some(reports),
        ..SourceChange::default()
    };
    store.change_source(&lab, &off(false)).unwrap();
    assert_eq!(store.building_question(&lab).unwrap().text(), quiet);
    store.change_source(&lab, &off(true)).unwrap();
    let local = scene.publisher.building_question(&id(Store::LOCAL));
    let local = local.unwrap().with_reports(true).text();
    assert!(local.contains("releases that were published here") && local.contains("with your key"));
    assert!(!local.contains("goes back"), "{local}");
    assert!(!store.root().join("building").exists());
    assert!(store.allow_building(&question).unwrap());
    assert!(!store.allow_building(&question).unwrap());
    let text = fs::read_to_string(scene.permission("lab")).unwrap();
    let key = &scene.linked.keys[0];
    assert_eq!(text, format!("url = \"{URL}\"\nkeys = [\"{key}\"]\n"));
    // The file that every Rampe reads is as it was.
    let source = fs::read_to_string(store.root().join("sources/lab.toml")).unwrap();
    assert!(!source.contains("build"), "{source}");
    for name in ["nobody", Store::LOCAL] {
        refused(store.building_question(&id(name)), Kind::NotFound, "");
        assert!(!store.allows_building(&id(name)));
    }
    refused(
        store.forbid_building(&id("nobody")),
        Kind::NotFound,
        "nobody",
    );

    // Whoever renames it takes it along, and nothing stays for the next one.
    once_free(|| store.rename_source(&lab, &id("workshop")));
    assert!(store.allows_building(&id("workshop")) && !store.allows_building(&lab));
    assert!(!scene.permission("lab").exists());
    let other = Linked::new(lab.clone(), URL.parse().unwrap(), scene.linked.keys.clone());
    fs::write(scene.permission("lab"), &text).unwrap();
    store.add_source(&other).unwrap();
    assert!(!scene.permission("lab").exists(), "it is a new one");
    store.remove_source(&id("workshop")).unwrap();
    assert!(!scene.permission("workshop").exists());
    fs::write(scene.permission("attic"), &text).unwrap();
    store.rename_source(&lab, &id("attic")).unwrap();
    assert!(!scene.permission("attic").exists());
}

#[test]
fn what_was_published_here_can_be_allowed_too() {
    let scene = Scene::new();
    let release = scene.publish();
    let store = &scene.publisher;
    let local = store.trusted(&id(Store::LOCAL)).unwrap();
    let release = local
        .release(&id("demo"), &release.record().release)
        .unwrap();
    assert_eq!(store.state(&release, &here()), State::BuildingNotAllowed);
    let making = store.start_making(&local, &release, &here(), false, &|| true);
    refused(
        making,
        Kind::Unavailable,
        "`rampe source set local --build on`",
    );
    allow(store, Store::LOCAL);
    let making = store.start_making(&local, &release, &here(), false, &|| true);
    finish(store, making.unwrap().unwrap()).unwrap();
    let build = store.local_build(&local, &release, &here()).unwrap();
    // The key of this computer is another one now.
    let keys = store.root().join("keys");
    fs::rename(&keys, store.root().join("tmp/old")).unwrap();
    store.create_key().unwrap();
    assert!(!store.allows_building(&id(Store::LOCAL)));
    refused(start(store, build), Kind::Unavailable, "isn't allowed");
    // Somebody allows it for the new one. What the old one signed isn't meant.
    let question = store.building_question(&id(Store::LOCAL)).unwrap();
    store.allow_building(&question).unwrap();
    refused(
        store.start_making(&local, &release, &here(), true, &|| true),
        Kind::Unavailable,
        "isn't allowed",
    );
}

/// A rename is a few steps, and a computer can stop between any two of them.
#[test]
fn a_rename_that_was_interrupted_takes_the_permission_along() {
    let journal = r#"{"from": "lab", "to": "workshop"}"#;
    for steps in 0..5 {
        let scene = Scene::new();
        scene.publish();
        scene.allow();
        let want = SourceChange {
            new_apps: Some(Preparation::All),
            ..SourceChange::default()
        };
        scene.store.change_source(&id("lab"), &want).unwrap();
        let root = scene.store.root();
        fs::write(root.join("rename.json"), journal).unwrap();
        let all = [
            ("releases/lab", "releases/workshop"),
            ("prepare/lab.toml", "prepare/workshop.toml"),
            ("building/lab.toml", "building/workshop.toml"),
            ("sources/lab.toml", "sources/workshop.toml"),
        ];
        for (from, to) in &all[..steps] {
            fs::rename(root.join(from), root.join(to)).unwrap();
        }
        if steps < 4 {
            assert!(!scene.store.allows_building(&id("workshop")), "{steps}");
        }
        let store = Store::open(root).unwrap();
        assert!(!root.join("rename.json").exists());
        assert!(
            store.allows_building(&id("workshop")),
            "after {steps} steps"
        );
        assert!(!store.allows_building(&id("lab")));
    }
    // Something is in its way, and then it is all as it was.
    for was_moved in [false, true] {
        let scene = Scene::new();
        scene.publish();
        scene.allow();
        let root = scene.store.root();
        fs::write(root.join("rename.json"), journal).unwrap();
        fs::write(root.join("sources/workshop.toml"), "").unwrap();
        if was_moved {
            for (from, to) in [
                ("releases/lab", "releases/workshop"),
                ("building/lab.toml", "building/workshop.toml"),
            ] {
                fs::rename(root.join(from), root.join(to)).unwrap();
            }
        }
        let store = Store::open(root).unwrap();
        assert!(!root.join("rename.json").exists());
        assert!(store.allows_building(&id("lab")));
    }
}

/// A release from a repository on GitHub, whose files are here.
fn from_repository(scene: &Scene) -> (LinkedRepository, Release) {
    let release = scene.publish();
    let store = &scene.store;
    let keys = scene.linked.keys.clone();
    let linked = LinkedRepository::new(id("apps"), "owner/apps".parse().unwrap(), keys);
    store.add_repository(&linked).unwrap();
    let release = keep_from_repository(scene, &release);
    (linked, release)
}

/// As if it was synced from there.
fn keep_from_repository(scene: &Scene, release: &Release) -> Release {
    let store = &scene.store;
    let name = release.record().release.as_str();
    let from = store.root().join("releases/lab/demo").join(name);
    let to = store.root().join("releases/apps/demo").join(name);
    fs::create_dir_all(&to).unwrap();
    for file in ["release.json", "release.sig"] {
        fs::copy(from.join(file), to.join(file)).unwrap();
    }
    fs::write(to.join("repository"), "owner/apps\n").unwrap();
    let source = store.trusted(&id("apps")).unwrap();
    let release = source.release(&id("demo"), &release.record().release);
    release.unwrap()
}

#[test]
fn a_repository_has_a_permission_of_its_own_and_hears_of_nothing() {
    let scene = Scene::new();
    let (linked, release) = from_repository(&scene);
    let store = &scene.store;
    let source = store.trusted(&id("apps")).unwrap();
    let make = |source: &TrustedSource| {
        let making = store.start_making(source, &release, &here(), true, &|| true)?;
        finish(store, making.unwrap())
    };
    // `lab` has the same key and the same release, and says nothing about this one.
    scene.allow();
    assert_eq!(store.state(&release, &here()), State::BuildingNotAllowed);
    refused(
        make(&source),
        Kind::Unavailable,
        "`rampe source set apps --build on`",
    );
    allow(store, "apps");
    let text = fs::read_to_string(scene.permission("apps")).unwrap();
    let key = &linked.keys[0];
    assert_eq!(
        text,
        format!(
            "repository = \"owner/apps\"\napi = \"https://api.github.com\"\nkeys = [\"{key}\"]\n"
        )
    );
    let built = make(&source).unwrap();
    assert_eq!(built.repository, Some(linked.repository.clone()));
    let run = start(
        store,
        store.local_build(&source, &release, &here()).unwrap(),
    )
    .unwrap();
    assert_eq!(run.report, Sending::Off);
    let text = store.building_question(&id("apps")).unwrap();
    let text = text.with_reports(true).text();
    assert!(!text.contains("goes back"), "{text}");

    // One with the same key in another place is another source.
    let file = store.root().join("github/apps.toml");
    let before = fs::read_to_string(&file).unwrap();
    for (from, to) in [
        ("owner/apps", "owner/other"),
        ("https://api.github.com", "https://github.example.com"),
    ] {
        let other = before.replace(from, to);
        assert_ne!(other, before);
        fs::write(&file, other).unwrap();
        assert!(!store.allows_building(&id("apps")), "{to}");
        // `apps` is that one now, and never had this release.
        let now = store.trusted(&id("apps")).unwrap();
        let local = store.local_build(&now, &release, &here());
        refused(
            local,
            match to {
                "owner/other" => Kind::Refused,
                _ => Kind::Unavailable,
            },
            "apps",
        );
    }
    fs::write(&file, before).unwrap();
    assert!(store.allows_building(&id("apps")));

    // A build server gets the name from an older Rampe, with the same key.
    let local = store.local_build(&source, &release, &here()).unwrap();
    let taken = store.root().join("sources/apps.toml");
    let server = format!("url = \"{URL}\"\nkeys = [\"{key}\"]\nreports = true\n");
    fs::write(&taken, server).unwrap();
    assert!(!store.allows_building(&id("apps")));
    refused(start(store, local), Kind::NotFound, "apps");
    refused(make(&source), Kind::NotFound, "apps");
    // Its own permission is one that the repository doesn't have after it is gone.
    allow(store, "apps");
    refused(make(&source), Kind::NotFound, "apps");
    once_free(|| store.rename_added(&id("apps"), &id("server")));
    assert!(store.allows_building(&id("server")) && !store.allows_building(&id("apps")));
    allow(store, "apps");
    // What was here went with the server, until the repository is asked again.
    keep_from_repository(&scene, &release);

    once_free(|| store.rename_added(&id("apps"), &id("games")));
    assert!(store.allows_building(&id("games")) && !store.allows_building(&id("apps")));
    let source = store.trusted(&id("games")).unwrap();
    let release = source
        .release(&id("demo"), &release.record().release)
        .unwrap();
    assert_eq!(store.state(&release, &here()), State::BuiltHere);
    let kept = fs::read_to_string(scene.permission("games")).unwrap();
    once_free(|| store.remove_added(&id("games")));
    assert!(!scene.permission("games").exists());
    // Whoever adds one starts anew.
    fs::write(scene.permission("games"), kept).unwrap();
    let again = LinkedRepository {
        name: id("games"),
        ..linked
    };
    store.add_repository(&again).unwrap();
    assert!(!store.allows_building(&id("games")));
}

#[test]
fn a_repository_whose_rename_was_interrupted_keeps_its_permission() {
    for steps in 0..4 {
        let scene = Scene::new();
        from_repository(&scene);
        allow(&scene.store, "apps");
        let root = scene.store.root();
        let journal = r#"{"from": "apps", "to": "games"}"#;
        fs::write(root.join("github/rename.json"), journal).unwrap();
        let all = [
            ("releases/apps", "releases/games"),
            ("building/apps.toml", "building/games.toml"),
            ("github/apps.toml", "github/games.toml"),
        ];
        for (from, to) in &all[..steps] {
            fs::rename(root.join(from), root.join(to)).unwrap();
        }
        let store = Store::open(root).unwrap();
        assert!(store.allows_building(&id("games")), "after {steps} steps");
        assert!(!store.allows_building(&id("apps")));
    }
    // Since it began, a build server got the old name, and what lies there now is its own.
    let scene = Scene::new();
    from_repository(&scene);
    let root = scene.store.root();
    let journal = r#"{"from": "apps", "to": "games"}"#;
    fs::write(root.join("github/rename.json"), journal).unwrap();
    let key = &scene.linked.keys[0];
    let server = format!("url = \"{URL}\"\nkeys = [\"{key}\"]\nreports = true\n");
    fs::write(root.join("sources/apps.toml"), &server).unwrap();
    fs::create_dir_all(root.join("building")).unwrap();
    let its = format!("url = \"{URL}\"\nkeys = [\"{key}\"]\n");
    fs::write(root.join("building/apps.toml"), its).unwrap();
    let store = Store::open(root).unwrap();
    assert!(store.allows_building(&id("apps")) && !store.allows_building(&id("games")));
}

/// Nothing that somebody gets by downloading, preparing or starting comes from a build here.
#[test]
fn what_was_built_here_never_passes_for_what_was_published() {
    let scene = Scene::new();
    let release = scene.publish();
    scene.allow();
    let want = SourceChange {
        apps: [(id("demo"), Preparation::All)].into(),
        ..SourceChange::default()
    };
    scene.store.change_source(&id("lab"), &want).unwrap();
    let source = scene.online();
    let store = &scene.store;
    let nothing_ready = |line: &str| {
        let go_on = &mut |_| ControlFlow::Continue(());
        refused(
            store.download(&source, &release, &here(), go_on),
            Kind::Unavailable,
            line,
        );
        refused(
            store.prepare(&source, &release, &here()),
            Kind::Unavailable,
            line,
        );
        assert!(!store.is_unpacked(&release, &here()));
        let ahead = store.look_ahead(&here(), &Care::default(), jiff::Timestamp::now(), &|_| {
            false
        });
        let ahead = ahead.unwrap();
        assert!(ahead.next.is_none() && ahead.wanted.is_empty());
        assert_eq!(
            fs::read_dir(store.root().join("builds")).unwrap().count(),
            0
        );
    };
    nothing_ready("can be built on this computer");
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    scene.build(&release).unwrap();
    nothing_ready("was built on this computer");
    assert_eq!(scene.state(&release), State::BuiltHere);
    assert_eq!(scene.marks(), ["built"]);

    // One with a build for this platform isn't built here, also if it says how and its build is
    // not here or gone.
    let both = scene.publish_for(here().as_str(), GOOD);
    for state in [State::Available, State::Expired] {
        assert_eq!(scene.state(&both), state);
        let error = scene.making(&both, false);
        refused(error, Kind::Unavailable, "has a build for");
        let checked = store.check_making(&scene.source(), &both, &here());
        refused(checked, Kind::Unavailable, "has a build for");
        refused(scene.local(&both), Kind::Unavailable, "has a build for");
        let dir = store.root().join("releases/lab/demo");
        fs::write(dir.join(both.record().release.as_str()).join("expired"), "").unwrap();
    }
    // Neither is one that doesn't say how, or that says that it can't be done here.
    for says in [
        "needs = \"luck\"",
        &format!("targets = [\"{}\"]\n{GOOD}", other()),
    ] {
        let release = scene.publish_for(other(), says);
        assert_eq!(scene.state(&release), State::NotForThisPlatform);
        refused(
            scene.making(&release, false),
            Kind::Unavailable,
            "has no build for",
        );
    }
    // Nor anything for another platform.
    let elsewhere: Target = other().parse().unwrap();
    let made = store.start_making(&scene.source(), &release, &elsewhere, false, &|| true);
    refused(made, Kind::Unavailable, "nothing is built here for");
    assert_eq!(scene.marks(), ["built"]);
}

#[test]
fn a_build_that_fails_or_is_stopped_leaves_its_log() {
    let scene = Scene::new();
    scene.allow();
    let failed = scene.publish_build("echo made > thing; echo no compiler >&2; exit 4");
    let run = scene.build(&failed).unwrap();
    assert_eq!(run.outcome, Outcome::Exited { code: 4 });
    assert_eq!(
        (&run.report, run.made_here),
        (&Sending::Unsent, Some(MadeHere::Build))
    );
    assert!(scene.log(&run).ends_with("no compiler\n"));
    assert!(run.is_waiting());
    assert!(scene.made().is_empty());
    assert_eq!(scene.state(&failed), State::NeedsBuilding);

    // It never started, and that is what the publisher has to hear as well.
    let missing = GOOD.replace("\"sh\", \"build.sh\"", "\"no-such-compiler\"");
    let missing = scene.publish_for(other(), &missing);
    refused(
        scene.build(&missing),
        Kind::BuildFailed,
        "`no-such-compiler`",
    );
    let run = scene.store.runs().unwrap().remove(0);
    assert!(matches!(&run.outcome, Outcome::Failed { error } if error.contains("PATH")));
    assert_eq!(run.report, Sending::Unsent);
    assert!(scene.log(&run).starts_with("[rampe: this is a build of"));
    assert!(scene.made().is_empty());

    // Killed by something else is failed, and stopped by somebody isn't.
    let killed = scene.publish_build("kill -9 $$");
    let run = scene.build(&killed).unwrap();
    assert_eq!(run.outcome, Outcome::Killed { signal: 9 });
    assert_eq!(run.report, Sending::Unsent);
    let slow = scene.publish_build("sleep 60 & wait");
    let making = scene.making(&slow, false).unwrap().unwrap();
    let running = run::build(&scene.store, making, false, Limits::default(), None);
    let run = running
        .unwrap()
        .unwrap()
        .wait(&AtomicBool::new(true))
        .unwrap();
    assert_eq!(run.outcome, Outcome::Killed { signal: 15 });
    assert_eq!(run.report, Sending::Off);
    assert!(scene.made().is_empty());
    let run = scene.store.set_note(&run.run, "too slow").unwrap();
    assert_eq!(run.note_report, Sending::Off, "a note about it stays too");

    // Many tools end well when they are asked to end. That is no build.
    let polite = scene.publish_build("trap 'echo bye; exit 0' TERM; echo > out; sleep 60 & wait");
    // And this one is through when somebody asks, who has asked all the same.
    let quick = scene.publish_build("exit 0");
    for release in [&polite, &quick] {
        let making = scene.making(release, false).unwrap().unwrap();
        let running = run::build(&scene.store, making, false, Limits::default(), None);
        let running = running.unwrap().unwrap();
        // It is there before the trap is, or has ended.
        std::thread::sleep(Duration::from_millis(500));
        let run = running.wait(&AtomicBool::new(true)).unwrap();
        assert_eq!(run.outcome, Outcome::Exited { code: 0 });
        assert_eq!(run.report, Sending::Off);
        assert!(scene.made().is_empty());
        assert_eq!(scene.state(release), State::NeedsBuilding);
    }

    // Nor if somebody said so, or the server gets no reports.
    let making = scene.making(&failed, false).unwrap().unwrap();
    let running = run::build(&scene.store, making, true, Limits::default(), None);
    let run = running
        .unwrap()
        .unwrap()
        .wait(&AtomicBool::new(false))
        .unwrap();
    assert_eq!(run.report, Sending::Off);
    let quiet = SourceChange {
        reports: Some(false),
        ..SourceChange::default()
    };
    scene.store.change_source(&id("lab"), &quiet).unwrap();
    assert_eq!(scene.build(&failed).unwrap().report, Sending::Off);
    // And there is nobody for a repository.
    scene.write("build.sh", "exit 1");
    let (_, release) = from_repository(&scene);
    allow(&scene.store, "apps");
    let source = scene.store.trusted(&id("apps")).unwrap();
    let making = scene
        .store
        .start_making(&source, &release, &here(), false, &|| true);
    let run = finish(&scene.store, making.unwrap().unwrap()).unwrap();
    assert_eq!(
        (&run.report, &run.note_report),
        (&Sending::Off, &Sending::Off)
    );
}

/// The source says that there is nothing to do before it starts.
#[test]
fn without_a_command_the_source_is_what_starts() {
    let scene = Scene::new();
    let release = scene.publish_for(other(), "run.play = [\"sh\", \"app.sh\"]");
    let making = |scene: &Scene| scene.making(&release, false).unwrap().unwrap();
    scene.allow();
    let first = making(&scene);
    scene.store.forbid_building(&id("lab")).unwrap();
    let built = run::build(&scene.store, first, false, Limits::default(), None);
    refused(built, Kind::Unavailable, "isn't allowed");
    assert!(scene.made().is_empty());
    scene.allow();
    let built = run::build(&scene.store, making(&scene), false, Limits::default(), None);
    assert!(built.unwrap().is_none());
    assert!(scene.store.runs().unwrap().is_empty());
    assert_eq!(scene.state(&release), State::BuiltHere);
    scene.run(&release).unwrap();
    assert_eq!(scene.marks(), ["started"]);
    // Only what `run` names can be started from source.
    let request = Request {
        action: Some(id("test")),
        ..Request::default()
    };
    let started = run::start_local(&scene.store, scene.local(&release).unwrap(), request, None);
    refused(started, Kind::Unavailable, "doesn't run on");
}

/// Programs of the release have made what is in there.
#[test]
fn a_build_that_plays_tricks_starts_nothing_outside() {
    let good = "mkdir -p out; cp app.sh out/app; chmod +x out/app; ";
    let outside = tempfile::tempdir().unwrap();
    let program = outside.path().join("out/app");
    fs::create_dir(program.parent().unwrap()).unwrap();
    fs::write(&program, "#!/bin/sh\necho outside\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let there = outside.path().display();
    // The build succeeds and there is nothing that counts as built.
    for (trick, says) in [
        (
            format!("cd ..; rm -rf tree; ln -s '{there}' tree"),
            "is gone",
        ),
        ("cd ..; rm -rf tree".into(), "is gone"),
        ("cd ..; rm -rf tree; echo > tree".into(), "is gone"),
        ("cd ../../..; rm -rf made-here/*".into(), "is gone"),
        ("cd ..; mkdir -p made.json/x".into(), "made.json"),
    ] {
        let scene = Scene::new();
        scene.allow();
        let release = scene.publish_build(&format!("{good}{trick}"));
        let error = scene.build(&release).unwrap_err();
        assert!(error.message.contains(says), "{trick}: {error}");
        assert_eq!(scene.state(&release), State::NeedsBuilding, "{trick}");
        assert!(scene.made().is_empty(), "{trick}");
        let run = scene.store.runs().unwrap().remove(0);
        assert!(run.outcome.is_success(), "its end is recorded all the same");
        assert!(program.exists(), "{trick}");
    }
    // It counts as built, and its program is none.
    for (trick, says) in [
        (
            format!("ln -sf '{there}/out/app' out/app"),
            "somewhere else",
        ),
        (
            format!("rm -r out; ln -s '{there}/out' out"),
            "somewhere else",
        ),
        ("ln -sf /bin/sh out/app".into(), "somewhere else"),
        (
            "ln -sf ../../../../sources/lab.toml out/app".into(),
            "somewhere else",
        ),
        (
            "rm out/app; mkfifo out/app; chmod +x out/app".into(),
            "no file",
        ),
        ("rm out/app; mkdir out/app".into(), "no file"),
        ("chmod u+s out/app".into(), "rights of its owner"),
        ("chmod -x out/app".into(), "not executable"),
        ("rm out/app".into(), "isn't there"),
    ] {
        let scene = Scene::new();
        scene.allow();
        let release = scene.publish_build(&format!("{good}{trick}"));
        scene.build(&release).unwrap();
        assert_eq!(scene.state(&release), State::BuiltHere, "{trick}");
        let error = scene.run(&release).map(|_| ()).unwrap_err();
        assert_eq!(error.kind, Kind::Unavailable, "{trick}: {error}");
        assert!(error.message.contains(says), "{trick}: {error}");
        assert_eq!(scene.store.runs().unwrap().len(), 1, "{trick}");
        assert!(scene.marks().is_empty(), "{trick}");
    }
    // The same done later, while somebody has it.
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let local = scene.local(&release).unwrap();
    let tree = scene.made().remove(0).join("tree");
    fs::remove_file(tree.join("out/app")).unwrap();
    symlink(&program, tree.join("out/app")).unwrap();
    refused(
        start(&scene.store, local),
        Kind::Unavailable,
        "somewhere else",
    );
    let local = scene.local(&release).unwrap();
    fs::remove_dir_all(&tree).unwrap();
    symlink(outside.path(), &tree).unwrap();
    refused(
        start(&scene.store, local),
        Kind::Unavailable,
        "has no build for",
    );
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    assert_eq!(scene.marks(), ["built"]);
    // Removing it follows no link.
    once_free(|| scene.build(&release));
    assert!(program.exists());
}

/// What `made.json` says decides, and only about its own directory.
#[test]
fn a_note_for_something_else_makes_nothing_built() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let file = scene.made().remove(0).join("made.json");
    let text = fs::read_to_string(&file).unwrap();
    let copy = scene.path("copy");
    fs::write(&copy, &text).unwrap();
    let id = scene.made()[0]
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    for bad in ["", "{}", &text.replace(&id, &"0".repeat(64))] {
        fs::write(&file, bad).unwrap();
        assert_eq!(scene.state(&release), State::NeedsBuilding, "{bad}");
        refused(scene.local(&release), Kind::Unavailable, "has no build for");
    }
    fs::remove_file(&file).unwrap();
    symlink(&copy, &file).unwrap();
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    fs::remove_file(&file).unwrap();
    fs::write(&file, &text).unwrap();
    assert_eq!(scene.state(&release), State::BuiltHere);
    // Whole and right, and somewhere else.
    let dir = scene.made().remove(0);
    fs::rename(&dir, scene.path("elsewhere")).unwrap();
    symlink(scene.path("elsewhere"), &dir).unwrap();
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    refused(scene.local(&release), Kind::Unavailable, "has no build for");
    scene.build(&release).unwrap();
    assert!(fs::symlink_metadata(&dir).unwrap().is_dir());
    assert!(scene.path("elsewhere/made.json").exists());
}

#[test]
fn one_thing_at_a_time_happens_in_a_directory() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    let making = scene.making(&release, false).unwrap().unwrap();
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    let clean = || {
        let now = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48);
        scene.store.clean(&STRICT, now, false).unwrap()
    };
    let busy = |again| refused(scene.making(&release, again), Kind::Busy, "is being built");
    busy(false);
    busy(true);
    assert!(clean().expired().next().is_none());
    refused(
        scene.store.remove(&ReleaseRef::from(&release)),
        Kind::Busy,
        "",
    );
    refused(
        scene.store.rename_source(&id("lab"), &id("new")),
        Kind::Busy,
        "",
    );
    assert_eq!(scene.made().len(), 1);
    let running = run::build(&scene.store, making, false, Limits::default(), None);
    busy(true);
    clean();
    running
        .unwrap()
        .unwrap()
        .wait(&AtomicBool::new(false))
        .unwrap();

    // Two can run from it, and nobody builds or removes it meanwhile.
    let one = scene.local(&release).unwrap();
    let two = scene.local(&release).unwrap();
    busy(true);
    assert!(
        scene.making(&release, false).unwrap().is_none(),
        "it is there"
    );
    drop(one);
    busy(true);
    assert!(clean().expired().next().is_none());
    assert_eq!(scene.made().len(), 1);
    start(&scene.store, two).unwrap();
    once_free(|| scene.build(&release));
    assert_eq!(scene.marks(), ["built", "started", "built"]);
}

/// Another release with the same source and the same words about it has the same build.
#[test]
fn what_was_built_goes_with_the_last_release_that_it_belongs_to() {
    let scene = Scene::new();
    scene.allow();
    let one = scene.publish();
    let before = scene.store.usage().unwrap();
    assert_eq!(before.made_here, 0);
    scene.build(&one).unwrap();
    let two = scene.publish();
    assert_eq!(scene.state(&two), State::BuiltHere);
    let usage = scene.store.usage().unwrap();
    assert!(usage.made_here > 0);
    let bytes = |release: &Release| {
        let name = ReleaseRef::from(release);
        let mut all = usage.releases.iter();
        all.find(|r| r.release == name).unwrap().bytes
    };
    let source = one.record().source().unwrap().size;
    assert_eq!(bytes(&one), usage.made_here + source);
    assert_eq!(bytes(&two), bytes(&one));
    // Other words are another build, although the source is almost the same.
    let other_words = scene.publish_for(other(), &GOOD.replace("one two", "three"));
    assert_eq!(scene.state(&other_words), State::NeedsBuilding);
    once_free(|| scene.store.remove(&ReleaseRef::from(&other_words)));

    once_free(|| scene.store.remove(&ReleaseRef::from(&one)));
    assert_eq!(scene.made().len(), 1);
    scene.run(&two).unwrap();
    once_free(|| scene.store.remove_files(&ReleaseRef::from(&two)));
    assert!(scene.made().is_empty());
}

const STRICT: Policy = Policy {
    keep_newest: 0,
    keep_days: 0,
    max_total_mb: 1000,
    max_reports: 1000,
    max_reports_mb: 1000,
};

#[test]
fn a_cleanup_takes_what_was_built_with_the_files_of_its_release() {
    let scene = Scene::new();
    scene.allow();
    // It leaves directories that nobody may change, as some package managers do.
    let release = scene.publish_build(
        "mkdir -p out/deep/er; cp app.sh out/app; chmod +x out/app; echo > out/deep/er/x; chmod 500 out/deep/er out/deep; chmod 0 out/deep/er; chmod 500 .",
    );
    scene.build(&release).unwrap();
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48);
    let keep = Policy {
        keep_newest: 1,
        ..STRICT
    };
    let kept = scene.store.clean(&keep, later, false).unwrap();
    assert!(kept.expired().next().is_none());
    assert_eq!(scene.state(&release), State::BuiltHere);
    // It counts for the size, and only then it is over.
    let over = scene
        .store
        .clean(
            &Policy {
                max_total_mb: 0,
                ..keep
            },
            later,
            true,
        )
        .unwrap();
    assert!(over.over.unwrap().newest > scene.store.usage().unwrap().made_here);

    let planned = scene.store.clean(&STRICT, later, true).unwrap();
    assert_eq!(scene.made().len(), 1);
    let cleaned = scene.store.clean(&STRICT, later, false).unwrap();
    let gone: Vec<_> = cleaned.expired().cloned().collect();
    assert_eq!(gone, [ReleaseRef::from(&release)]);
    assert_eq!(planned.releases[0].frees, cleaned.releases[0].frees);
    assert!(scene.made().is_empty());
    let tmp = fs::read_dir(scene.store.root().join("tmp")).unwrap();
    assert_eq!(tmp.count(), 0, "nothing of it is left");
    assert_eq!(scene.store.usage().unwrap().made_here, 0);
    // The source can still come from the server.
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    refused(scene.making(&release, false), Kind::Unavailable, "--source");
}

#[test]
fn garbage_goes_and_nothing_else() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let here = scene.store.root().join("made-here");
    let now = jiff::Timestamp::now();
    let clean = || scene.store.clean_by_policy(now, false).unwrap();
    let names = || -> BTreeSet<String> {
        let entries = fs::read_dir(&here).unwrap();
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    let id = names().pop_first().unwrap();
    // What a crash left of a build that is known, of one that isn't, and somebody's own file.
    let [unknown, own] = ["1".repeat(64), "notes.txt".to_owned()];
    fs::create_dir_all(here.join(&unknown).join("tree/x")).unwrap();
    fs::write(here.join(&own), "mine").unwrap();
    clean();
    assert_eq!(names(), [id.clone(), own.clone()].into());
    fs::remove_file(here.join(&id).join("made.json")).unwrap();
    clean();
    assert_eq!(names(), [own].into());
    // One that is complete and belongs to no release goes as payloads do, but not under somebody
    // who is about to start it.
    once_free(|| scene.build(&release));
    let local = scene.local(&release).unwrap();
    let releases = scene.store.root().join("releases/lab/demo");
    fs::rename(&releases, scene.path("aside")).unwrap();
    clean();
    assert_eq!(names().len(), 2);
    drop(local);
    let cleaned = clean();
    assert!(cleaned.unreferenced > 0);
    assert_eq!(names().len(), 1);
}

#[test]
fn source_that_is_not_as_signed_is_never_built() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    let blob = release.record().source().unwrap().sha256.to_string();
    let blob = scene.store.root().join("blobs").join(blob);
    let good = fs::read(&blob).unwrap();
    let mut bad = good.clone();
    *bad.last_mut().unwrap() ^= 1;
    for bad in [&bad[..], b"", &good[..good.len() - 1]] {
        fs::write(&blob, bad).unwrap();
        refused(
            scene.making(&release, false),
            Kind::Refused,
            "the source of lab/demo/",
        );
        assert!(scene.made().is_empty());
    }
    fs::write(&blob, &good).unwrap();
    // Somebody stops it while it is unpacked.
    let source = scene.source();
    let stopped = scene
        .store
        .start_making(&source, &release, &here(), false, &|| false);
    refused(stopped, Kind::Unreachable, "was stopped");
    assert!(scene.made().is_empty() && scene.marks().is_empty());
    fs::remove_file(&blob).unwrap();
    refused(scene.making(&release, false), Kind::Unavailable, "--source");
}

/// What is there stays when there is nothing to build it from again.
#[test]
fn again_needs_the_source() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let blob = release.record().source().unwrap().sha256.to_string();
    fs::remove_file(scene.store.root().join("blobs").join(blob)).unwrap();
    refused(scene.making(&release, true), Kind::Unavailable, "--source");
    assert_eq!(scene.state(&release), State::BuiltHere);
    scene.run(&release).unwrap();
}

/// Two manifests at the top of one repository, with the same words about building.
#[test]
fn what_was_built_for_one_app_is_not_started_for_another() {
    let scene = Scene::new();
    scene.allow();
    scene.write(
        "build.sh",
        "mkdir out; echo \"echo I am $RAMPE_APP\" > out/app; chmod +x out/app",
    );
    let says = GOOD.replace("\"out/app\", \"play it\"", "\"sh\", \"out/app\"");
    let demo = scene.publish_app("demo", other(), &says);
    let chess = scene.publish_app("chess", other(), &says);
    let source = |release: &Release| release.record().source().unwrap().sha256.clone();
    assert_eq!(source(&chess), source(&demo));
    assert_eq!(chess.record().source_build, demo.record().source_build);

    scene.build(&demo).unwrap();
    assert_eq!(scene.state(&demo), State::BuiltHere);
    assert_eq!(scene.state(&chess), State::NeedsBuilding);
    refused(scene.local(&chess), Kind::Unavailable, "has no build for");
    scene.build(&chess).unwrap();
    assert_eq!(scene.made().len(), 2);
    for release in [&demo, &chess] {
        let run = scene.run(release).unwrap();
        let expected = format!("I am {}\n", release.record().app.id);
        assert!(scene.log(&run).ends_with(&expected), "{}", scene.log(&run));
    }
    once_free(|| scene.store.remove(&ReleaseRef::from(&demo)));
    assert_eq!(scene.state(&chess), State::BuiltHere);
}

/// The same record with the signature of another store.
fn signed_again(store: &Store, release: &Release) -> (String, String) {
    use ed25519_dalek::{Signer, SigningKey};
    let record = serde_json::to_string(release.record()).unwrap();
    let key = fs::read_to_string(store.root().join("keys/publish.key")).unwrap();
    let (_, seed) = key.trim().rsplit_once(':').unwrap();
    let seed: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
    let signed = SigningKey::from_bytes(&seed);
    let signed = signed.sign(format!("rampe release v1\0{record}").as_bytes());
    let signature = serde_json::json!({
        "key": store.public_key().unwrap().id(), "signature": hex::encode(signed.to_bytes()),
    });
    (record, signature.to_string())
}

/// The very same source, and the permission for one of them is no permission for the other.
#[test]
fn what_was_built_for_one_source_is_not_started_for_another() {
    for same_key in [true, false] {
        let scene = Scene::new();
        scene.allow();
        let release = scene.publish();
        let store = &scene.store;
        let publisher = Store::open(&scene.path("second")).unwrap();
        let (url, signer) = match same_key {
            true => ("https://other.example.com", &scene.publisher),
            false => {
                publisher.create_key().unwrap();
                (URL, &publisher)
            }
        };
        let keys = vec![signer.public_key().unwrap()];
        let linked = Linked::new(id("second"), url.parse().unwrap(), keys);
        store.add_source(&linked).unwrap();
        let (record, signature) = signed_again(signer, &release);
        let dir = store.root().join("releases/second/demo");
        let dir = dir.join(release.record().release.as_str());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("release.json"), record).unwrap();
        fs::write(dir.join("release.sig"), signature).unwrap();
        let source = store.trusted(&id("second")).unwrap();
        let second = source.release(&id("demo"), &release.record().release);
        let second = second.unwrap();
        assert_eq!(second.record(), release.record());
        allow(store, "second");

        scene.build(&release).unwrap();
        // An app that writes beside itself, for whatever reason.
        let app = scene.made().remove(0).join("tree/out/app");
        fs::write(&app, "#!/bin/sh\necho planted\n").unwrap();
        let log = scene.log(&scene.run(&release).unwrap());
        assert!(log.ends_with("planted\n"), "{log}");
        assert!(store.forbid_building(&id("lab")).unwrap());

        assert_eq!(scene.state(&second), State::NeedsBuilding, "{same_key}");
        refused(
            store.local_build(&source, &second, &here()),
            Kind::Unavailable,
            "has no build for",
        );
        let making = store.start_making(&source, &second, &here(), false, &|| true);
        finish(store, making.unwrap().unwrap()).unwrap();
        assert_eq!(scene.made().len(), 2);
        let local = store.local_build(&source, &second, &here()).unwrap();
        let log = scene.log(&start(store, local).unwrap());
        assert!(!log.contains("planted") && log.contains("play it"), "{log}");
        refused(scene.local(&release), Kind::Unavailable, "isn't allowed");

        // What one had goes with it, and that of the other stays.
        once_free(|| store.remove_source(&id("lab")));
        assert_eq!(scene.made().len(), 1);
        assert_eq!(scene.state(&second), State::BuiltHere);
    }
}

/// The name, the key and a new permission, but not the place: what somebody holds from before is
/// of another source.
#[test]
fn what_was_built_for_a_server_is_not_started_for_the_next_one() {
    let elsewhere = |scene: &Scene| {
        let key = scene.linked.keys[0].to_string();
        older_gives_name(scene, "https://other.example.com", &key);
        let question = scene.store.building_question(&id("lab")).unwrap();
        assert!(scene.store.allow_building(&question).unwrap());
    };
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let local = scene.local(&release).unwrap();
    elsewhere(&scene);
    assert_eq!(scene.state(&release), State::NeedsBuilding);
    refused(start(&scene.store, local), Kind::NotFound, "lab");
    assert_eq!(scene.marks(), ["built"]);

    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    let making = scene.making(&release, false).unwrap().unwrap();
    elsewhere(&scene);
    refused(finish(&scene.store, making), Kind::NotFound, "lab");
    assert!(scene.marks().is_empty());
}

/// A Rampe that was killed holds no lock, and its app goes on in there.
#[test]
fn what_an_app_still_runs_in_stays_whatever_is_known_of_it() {
    // Ends by itself after a while, also if this test fails and nobody opens the gate.
    let wait = "n=0; while ! test -e gate && test $n -lt 3000; do n=$((n + 1)); sleep 0.02; done";
    let says = GOOD.replace(
        "\"out/app\", \"play it\"",
        &format!("\"sh\", \"-c\", \"{wait}\""),
    );
    type Lose = fn(&Scene, &RunRecord);
    let cases: [(&str, Lose); 3] = [
        ("nothing", |_, _| {}),
        ("its source is another one now", |scene, _| {
            let key = scene.linked.keys[0].to_string();
            older_gives_name(scene, "https://other.example.com", &key);
        }),
        ("nobody can tell what it runs", |scene, run| {
            let marker = scene.store.run_dir(&run.run).join("made-here");
            assert!(marker.exists());
            fs::write(marker, "?").unwrap();
        }),
    ];
    for (what, lose) in cases {
        let scene = Scene::new();
        scene.allow();
        let release = scene.publish_for(other(), &says);
        scene.build(&release).unwrap();
        let local = scene.local(&release).unwrap();
        let running = run::start_local(&scene.store, local, Request::default(), None).unwrap();
        let run = running.record().clone();
        // Forgets the process and its locks, as a crash does.
        drop(running);
        lose(&scene, &run);
        // Its release is gone too, by hand.
        fs::remove_dir_all(scene.store.root().join("releases/lab/demo")).unwrap();
        let clean = || {
            let now = jiff::Timestamp::now();
            scene.store.clean_by_policy(now, false).unwrap();
            scene.made().len()
        };
        assert_eq!(clean(), 1, "{what}");
        let gate = scene.made().remove(0).join("tree/gate");
        fs::write(gate, "").unwrap();
        once_free(|| match clean() {
            0 => Ok(()),
            _ => Err(rampe_core::Error::new(Kind::Busy, what)),
        });
    }
}

#[test]
fn a_source_that_cannot_be_read_keeps_what_was_built_for_it() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish();
    scene.build(&release).unwrap();
    let file = scene.store.root().join("sources/lab.toml");
    let text = fs::read_to_string(&file).unwrap();
    let clean = || {
        let now = jiff::Timestamp::now();
        scene.store.clean_by_policy(now, false).unwrap();
        scene.made().len()
    };
    fs::write(&file, "keys =").unwrap();
    assert_eq!(clean(), 1);
    fs::write(&file, &text).unwrap();
    assert_eq!(clean(), 1);
    assert_eq!(scene.state(&release), State::BuiltHere);
    // With another key it is another source, and nothing is left of the first.
    older_gives_name(&scene, URL, &stranger());
    assert_eq!(clean(), 0);
}
