//! Releases that carry their source: what gets in, what stops it, and where it goes from there.

use std::cell::Cell;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use rampe_core::ahead::{Care, Margin};
use rampe_core::archive;
use rampe_core::cleanup::{Detail, Policy};
use rampe_core::linked::{Linked, Preparation, SourceChange};
use rampe_core::model::{Id, PayloadKind, Target};
use rampe_core::release::Release;
use rampe_core::repositories::LinkedRepository;
use rampe_core::source::{Directory, TrustedSource};
use rampe_core::store::{FileState, ReleaseRef, State, Store};
use rampe_core::worktree::{Limits, SourceTree};
use rampe_core::{Error, Kind, Result, github, publish, sync};

#[path = "common/alone.rs"]
mod alone;
#[path = "common/github.rs"]
mod fake;

/// A project in a git repository, and a store to publish it into.
struct Project {
    dir: tempfile::TempDir,
    store: Store,
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            // It would go on by itself, and change files while a test looks at them.
            "-c",
            "maintenance.auto=false",
            // Names that it refuses to add have to get into a repository all the same.
            "-c",
            "core.protectHFS=false",
            "-c",
            "core.protectNTFS=false",
        ])
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

fn other_target() -> &'static str {
    let here = Target::current();
    let mut known = Target::KNOWN.into_iter();
    known.find(|t| *t != here.as_str()).unwrap()
}

fn manifest(target: &str, source: &str) -> String {
    format!(
        "[app]\nid = \"demo\"\nname = \"Demo\"\n\
         [build.{target}]\ncommand = [\"sh\", \"build.sh\"]\noutput = \"out\"\n\
         [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n{source}"
    )
}

impl Project {
    fn new() -> Self {
        alone::without_own_git_settings();
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("store")).unwrap();
        store.create_key().unwrap();
        let project = Project { dir, store };
        fs::create_dir(project.path("")).unwrap();
        project.write(
            "rampe.toml",
            &manifest(Target::current().as_str(), "[source]\n"),
        );
        project.write(
            "build.sh",
            "mkdir -p out && cp app out/ && chmod +x out/app && echo x > left-by-build",
        );
        project.write("app", "#!/bin/sh\necho hello\n");
        project.write(".gitignore", "out/\nignored\n");
        project.git(&["init", "--quiet"]);
        // As git has it on a Mac, for what Rampe itself asks git.
        project.git(&["config", "core.protectHFS", "true"]);
        project.commit();
        project
    }

    /// One whose build is for another platform than this one.
    fn for_others() -> Self {
        let project = Self::new();
        project.write("rampe.toml", &manifest(other_target(), "[source]\n"));
        project.commit();
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("project").join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn link(&self, name: &str, target: &str) {
        symlink(target, self.path(name)).unwrap();
    }

    fn git(&self, args: &[&str]) {
        git(&self.path(""), args);
    }

    fn commit(&self) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", "Work"]);
    }

    fn plan_with(&self, change: impl FnOnce(&mut publish::Request)) -> Result<publish::Plan> {
        let mut request = publish::Request {
            manifest: self.path("rampe.toml"),
            ..publish::Request::default()
        };
        change(&mut request);
        publish::plan(request)
    }

    fn plan(&self) -> Result<publish::Plan> {
        self.plan_with(|_| {})
    }

    fn try_publish(&self, plan: &publish::Plan) -> Result<Release> {
        let release = publish::publish(&self.store, plan, &mut |_| {});
        // The build leaves it, and the next listing would stop because of it.
        let _ = fs::remove_file(self.path("left-by-build"));
        release
    }

    fn publish(&self) -> Release {
        self.try_publish(&self.plan().unwrap()).unwrap()
    }

    fn local(&self) -> TrustedSource {
        TrustedSource::local(&self.store).unwrap()
    }

    fn blob(&self, kind: PayloadKind, release: &Release) -> PathBuf {
        blob(&self.store, kind, release)
    }

    /// Writes `[source]` with these lines into the manifest, for this platform.
    fn source(&self, lines: &str) {
        let text = manifest(Target::current().as_str(), &format!("[source]\n{lines}\n"));
        self.write("rampe.toml", &text);
        self.git(&["add", "rampe.toml"]);
    }

    /// Stops before anything is built or stored.
    #[track_caller]
    fn refused(&self, parts: &[&str]) -> String {
        let error = self.plan().unwrap_err();
        assert_eq!(error.kind, Kind::Invalid, "{error}");
        for part in parts {
            assert!(error.message.contains(part), "{part}: {error}");
        }
        assert!(!self.path("out").exists());
        // Without source it is nobody's business.
        let plan = self.plan_with(|r| r.no_source = true).unwrap();
        assert!(plan.source.is_none());
        error.message
    }
}

fn blob(store: &Store, kind: PayloadKind, release: &Release) -> PathBuf {
    let mut payloads = release.record().payloads.iter();
    let payload = payloads.find(|p| p.kind == kind).unwrap();
    store.root().join("blobs").join(payload.sha256.as_str())
}

fn id(text: &str) -> Id {
    text.parse().unwrap()
}

/// The object `source` of a record.
fn says(release: &Release) -> serde_json::Value {
    serde_json::to_value(&release.record().source_build).unwrap()
}

/// The names below a directory, sorted, directories with a `/`.
fn tree(dir: &Path) -> Vec<String> {
    fn add(root: &Path, dir: &Path, names: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            match fs::symlink_metadata(&path).unwrap().is_dir() {
                true => {
                    names.push(format!("{name}/"));
                    add(root, &path, names);
                }
                false => names.push(name),
            }
        }
    }
    let mut names = Vec::new();
    add(dir, dir, &mut names);
    names.sort();
    names
}

const STRICT: Policy = Policy {
    keep_newest: 0,
    keep_days: 0,
    max_total_mb: 1000,
    max_reports: 1000,
    max_reports_mb: 1000,
};

/// When nothing counts any more as fetched or run lately.
fn tomorrow() -> jiff::Timestamp {
    jiff::Timestamp::now() + jiff::SignedDuration::from_hours(25)
}

/// Everything that is published, as `sync` leaves it in a launcher's store.
fn sync(project: &Project, store: &Store) {
    let apps = project.store.root().join("releases/local/demo");
    for release in fs::read_dir(apps).unwrap() {
        let release = release.unwrap();
        let to = store
            .root()
            .join("releases/lab/demo")
            .join(release.file_name());
        fs::create_dir_all(&to).unwrap();
        for file in ["release.json", "release.sig"] {
            fs::copy(release.path().join(file), to.join(file)).unwrap();
        }
    }
}

/// Nothing waits, and the disk that runs these tests may be as full as it likes.
fn careless() -> Care {
    Care {
        margin: Margin {
            bytes: 0,
            percent: 0,
        },
        ..Care::default()
    }
}

/// Wants everything ahead of time that `lab` has.
fn want_all(store: &Store) {
    let change = SourceChange {
        apps: [(id("demo"), Preparation::All)].into(),
        ..SourceChange::default()
    };
    store.change_source(&id("lab"), &change).unwrap();
}

/// A launcher that knows the project's store as `lab`.
fn launcher(project: &Project) -> (Store, TrustedSource) {
    let keys = vec![project.store.public_key().unwrap()];
    let store = Store::open(&project.dir.path().join("launcher")).unwrap();
    let url = "https://lab.example.com".parse().unwrap();
    let linked = Linked::new(id("lab"), url, keys.clone());
    store.add_source(&linked).unwrap();
    let directory = Directory::new(project.store.root(), id(Store::LOCAL));
    (store, TrustedSource::new(id("lab"), keys, directory))
}

#[test]
fn a_release_carries_what_git_tracks_as_it_is_now() {
    let project = Project::new();
    project.write("src/deep/main.rs", "fn main() {}\n");
    project.write("src/tool.sh", "#!/bin/sh\n");
    let tool = fs::Permissions::from_mode(0o755);
    fs::set_permissions(project.path("src/tool.sh"), tool).unwrap();
    project.write("gone", "");
    project.write("odd \"name\", 'it\u{e9}'", "odd");
    project.link("latest", "src/deep");
    project.link("src/up", "../app");
    project.commit();
    // Changed, deleted, ignored, added and not committed, and left behind by the build.
    project.write("app", "#!/bin/sh\necho changed\n");
    fs::remove_file(project.path("gone")).unwrap();
    project.write("ignored", "secret");
    project.write("new", "new");
    project.git(&["add", "new"]);
    fs::create_dir(project.path("empty")).unwrap();

    let plan = project.plan().unwrap();
    let names = [
        ".gitignore",
        "app",
        "build.sh",
        "latest",
        "new",
        "odd \"name\", 'it\u{e9}'",
        "rampe.toml",
        "src/",
        "src/deep/",
        "src/deep/main.rs",
        "src/tool.sh",
        "src/up",
    ];
    let source = plan.source.as_ref().unwrap();
    assert_eq!(source.count(), names.len() - 2);
    let release = project.try_publish(&plan).unwrap();
    let record = release.record();
    assert_eq!(record.format, 1);
    assert!(record.commit.as_ref().unwrap().dirty);
    let kinds: Vec<_> = record.payloads.iter().map(|p| p.kind).collect();
    assert_eq!(kinds, [PayloadKind::Build, PayloadKind::Source]);
    let json = serde_json::to_value(&record.payloads[1]).unwrap();
    let fields: Vec<_> = json.as_object().unwrap().keys().cloned().collect();
    assert_eq!(fields, ["kind", "sha256", "size", "unpacked_size"]);

    let to = project.dir.path().join("copy");
    let made = project
        .store
        .unpack_source(&project.local(), &release, &to, &|| true);
    assert_eq!(made.unwrap(), fs::canonicalize(&to).unwrap());
    assert_eq!(tree(&to), names);
    let app = fs::read_to_string(to.join("app")).unwrap();
    assert_eq!(app, "#!/bin/sh\necho changed\n");
    assert_eq!(
        fs::read_link(to.join("latest")).unwrap(),
        Path::new("src/deep")
    );
    let mode = |name: &str| fs::metadata(to.join(name)).unwrap().permissions().mode();
    assert_eq!(
        (mode("src/tool.sh") & 0o111, mode("app") & 0o111),
        (0o111, 0)
    );
    // The same bytes as if that directory had been packed as a build.
    let again = archive::pack(&to, &project.dir.path().join("again")).unwrap();
    assert_eq!(again.sha256, record.source().unwrap().sha256);

    // Unchanged source is one file, however many releases have it.
    let next = project.publish();
    assert_eq!(next.record().source(), record.source());
    let checked = project.store.check_file(record.source().unwrap()).unwrap();
    assert_eq!(checked, FileState::Ok);
    let runs = fs::read_dir(project.store.root().join("builds")).unwrap();
    assert_eq!(runs.count(), 0, "nothing was unpacked in the store");
}

#[test]
fn a_release_without_source_is_the_same_as_before() {
    let project = Project::new();
    let with = project.publish();
    let plan = project.plan_with(|r| r.no_source = true).unwrap();
    let without = project.try_publish(&plan).unwrap();
    project.write("rampe.toml", &manifest(Target::current().as_str(), ""));
    project.commit();
    let never = project.publish();
    let json = |release: &Release| {
        let mut json = serde_json::to_value(release.record()).unwrap();
        for own in ["release", "created", "commit", "version"] {
            json[own] = serde_json::Value::Null;
        }
        json
    };
    assert_eq!(json(&without), json(&never));
    let mut rest = json(&with);
    rest["payloads"].as_array_mut().unwrap().pop();
    assert_eq!(rest, json(&never), "only the payload is new");
}

#[test]
fn a_file_that_git_does_not_know_stops_publishing() {
    let project = Project::new();
    project.write("password", "hunter2");
    project.write("dir/new.rs", "");
    project.write("a\nb", "");
    let message = project.refused(&["neither tracked nor ignored", ", password. "]);
    assert!(message.contains("dir/new.rs"), "{message}");
    assert!(message.contains(r#""a\nb""#), "{message}");
    // Somebody else's repository, of which git says only the name.
    fs::remove_dir_all(project.path("dir")).unwrap();
    fs::remove_file(project.path("a\nb")).unwrap();
    fs::remove_file(project.path("password")).unwrap();
    project.plan().unwrap();
    git(project.dir.path(), &["init", "--quiet", "project/nested"]);
    project.write("nested/file", "");
    project.refused(&["neither tracked nor ignored", ": nested/."]);
    fs::remove_dir_all(project.path("nested")).unwrap();

    for number in 10..35 {
        project.write(&format!("new-{number}"), "");
    }
    let message = project.refused(&["new-10, ", "new-29 and 5 more"]);
    assert!(!message.contains("new-30"), "{message}");
}

#[test]
fn what_git_only_half_knows_is_refused_by_name() {
    let project = Project::new();
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(project.path(""))
        .output()
        .unwrap();
    let head = String::from_utf8(head.stdout).unwrap();
    let module = format!("160000,{},libs/engine", head.trim());
    project.git(&["update-index", "--add", "--cacheinfo", &module]);
    project.refused(&["submodules", "libs/engine"]);
    project.git(&["update-index", "--force-remove", "libs/engine"]);

    project.git(&["update-index", "--assume-unchanged", "app"]);
    project.refused(&["told not to look", "app"]);
    project.git(&["update-index", "--no-assume-unchanged", "app"]);

    project.write("art/raw.png", "");
    project.commit();
    project.plan().unwrap();
    project.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/art/"]);
    assert!(!project.path("art").exists());
    project.refused(&["sparse checkout", "art/raw.png"]);
    project.git(&["sparse-checkout", "disable"]);
    project.plan().unwrap();
}

#[test]
fn source_needs_git_and_says_where_it_is_in_the_repository() {
    let project = Project::new();
    fs::rename(project.path(".git"), project.dir.path().join("away")).unwrap();
    project.refused(&["the files that git tracks", "finds none"]);
    fs::rename(project.dir.path().join("away"), project.path(".git")).unwrap();

    // One app of several, with its own directory.
    let below = Project::new();
    let at_top = below.publish();
    fs::create_dir_all(below.path("games/one")).unwrap();
    for name in ["rampe.toml", "app", "build.sh", ".gitignore"] {
        fs::rename(below.path(name), below.path("games/one").join(name)).unwrap();
    }
    below.write("README", "about all of them");
    below.write("games/two/app", "another one");
    below.commit();
    // What lies beside it is not its business, also if git doesn't know it.
    below.write("games/two/forgotten", "");
    let plan = |no_source| {
        publish::plan(publish::Request {
            manifest: below.path("games/one/rampe.toml"),
            no_source,
            ..publish::Request::default()
        })
    };
    let release = below.try_publish(&plan(false).unwrap()).unwrap();
    fs::remove_file(below.path("games/one/left-by-build")).unwrap();
    let record = release.record();
    assert_eq!(record.format, 3);
    let says = record.source_build.as_ref().unwrap();
    let json = serde_json::to_value(says).unwrap();
    assert_eq!(json, serde_json::json!({"dir": "games/one"}));
    // And the files are the same as if it were alone.
    assert_eq!(record.source(), at_top.record().source());
    let without = below.try_publish(&plan(true).unwrap()).unwrap();
    assert_eq!(without.record().format, 1);
    fs::remove_file(below.path("games/one/left-by-build")).unwrap();
    // A link to something that is in the repository and not in the source.
    below.link("games/one/shared", "../two/app");
    below.commit();
    let error = plan(false).unwrap_err();
    assert!(
        error.message.contains("outside of the manifest's"),
        "{error}"
    );

    // A working tree of its own is as good as the first one.
    let tree = project.dir.path().join("tree");
    project.git(&["worktree", "add", "--quiet", tree.to_str().unwrap()]);
    let (one, two) = (
        SourceTree::list(&project.path(""), &[]).unwrap(),
        SourceTree::list(&tree, &[]).unwrap(),
    );
    assert_eq!((one.count(), one.bytes()), (two.count(), two.bytes()));
}

#[test]
fn links_must_lead_to_something_that_goes_along() {
    let secret = "the secret of somebody";
    for (link, target, expected) in [
        ("l", "/etc/hostname", "outside"),
        ("l", "../secret", "outside"),
        ("d/l", "../../secret", "outside"),
        ("l", "ignored", "not among the files that git tracks"),
        ("l", "gone", "not among"),
        ("l", "nothing", "not among"),
        ("l", "app/../app", "not among"),
        ("l", "app/", "not among"),
        ("l", "app/.", "not among"),
        ("l", ".git/config", "not among"),
        ("l", "l", "in a circle"),
        // Looks like the top, and is above it.
        ("l", "d/top/../secret", "outside"),
        ("l", "d/to-ignored", "not among"),
    ] {
        let project = Project::new();
        fs::write(project.dir.path().join("secret"), secret).unwrap();
        project.write("ignored", secret);
        project.write("gone", "");
        project.write("d/file", "");
        project.link("d/top", "..");
        if target == "d/to-ignored" {
            project.link("d/to-ignored", "../ignored");
        }
        project.link(link, target);
        project.commit();
        fs::remove_file(project.path("gone")).unwrap();
        fs::remove_file(project.path("left-by-build")).unwrap_or_default();
        let plan = project.plan();
        let error = plan.err().unwrap_or_else(|| panic!("{link} -> {target}"));
        assert_eq!(error.kind, Kind::Invalid);
        let named = format!("{link} leads to {target}");
        assert!(error.message.contains(&named), "{target}: {error}");
        assert!(error.message.contains(expected), "{target}: {error}");
    }
    // These are fine, and unpacking thinks so too.
    let project = Project::new();
    project.write("d/e/file", "");
    for (link, target) in [
        ("one", "d/e"),
        ("two", "one/file"),
        ("three", "d/e/"),
        ("d/e/up", ".."),
        ("four", "d/e/up/e/./up"),
        ("five", "."),
    ] {
        project.link(link, target);
    }
    project.commit();
    let release = project.publish();
    let to = project.dir.path().join("copy");
    let made = project
        .store
        .unpack_source(&project.local(), &release, &to, &|| true);
    assert!(made.unwrap().join("two").is_file());
}

#[test]
fn files_that_became_something_else_are_refused() {
    type Change = fn(&Project);
    let cases: [(Change, &str); 4] = [
        (
            |p| {
                fs::remove_file(p.path("d/file")).unwrap();
                fs::create_dir(p.path("d/file")).unwrap();
            },
            "it is a directory now",
        ),
        (
            |p| {
                fs::remove_file(p.path("d/file")).unwrap();
                let pipe = Command::new("mkfifo").arg(p.path("d/file")).status();
                assert!(pipe.unwrap().success());
            },
            "is not a file, directory or link",
        ),
        // Git doesn't say a word about a link that it ignores.
        (
            |p| {
                fs::rename(p.path("d"), p.dir.path().join("elsewhere")).unwrap();
                fs::write(p.path(".git/info/exclude"), "/d\n").unwrap();
                symlink("../elsewhere", p.path("d")).unwrap();
            },
            "is a link or a file now",
        ),
        (
            |p| {
                fs::remove_dir_all(p.path("")).unwrap();
                fs::create_dir(p.path("")).unwrap();
                p.write("rampe.toml", &manifest("linux-x86_64", "[source]\n"));
                p.git(&["init", "--quiet"]);
                fs::write(p.path(".git/info/exclude"), "*\n").unwrap();
            },
            "tracks no file",
        ),
    ];
    for (change, expected) in cases {
        let project = Project::new();
        project.write("d/file", "one");
        project.commit();
        change(&project);
        project.refused(&[expected]);
    }
}

#[test]
fn names_that_a_release_cannot_have_are_refused() {
    let project = Project::new();
    project.write("a\nb", "");
    project.write("tab\there", "");
    let bytes = std::ffi::OsString::from_vec(b"caf\xe9".to_vec());
    // Not every file system takes this one.
    let odd = fs::write(project.path("").join(&bytes), "").is_ok();
    project.commit();
    let message = project.refused(&["can't go into a release", r#""a\nb""#, r#""tab\there""#]);
    assert_eq!(message.contains(r"caf\xE9"), odd, "{message}");
}

#[test]
fn too_much_source_names_where_it_is() {
    let project = Project::new();
    project.write("art/raw/one.png", &"x".repeat(3000));
    project.write("art/raw/two.png", &"x".repeat(3000));
    project.write("art/small.png", &"x".repeat(10));
    project.write("src/main.rs", &"x".repeat(500));
    for number in 0..8 {
        project.write(&format!("tiles/{number}"), "");
    }
    project.commit();
    let list =
        |bytes, files| SourceTree::list_within(&project.path(""), &[], &Limits { bytes, files });
    list(10_000, 1000).unwrap();
    let error = list(6000, 1000).unwrap_err();
    for part in [
        "at most 6.0 kB",
        "art/raw (6.0 kB), src (500 B), . (",
        "--no-source",
    ] {
        assert!(error.message.contains(part), "{part}: {error}");
    }
    let error = list(10_000, 15).unwrap_err();
    for part in [
        "16 files, and at most 15",
        "tiles (8 files), . (4 files), art",
    ] {
        assert!(error.message.contains(part), "{part}: {error}");
    }
    let usual = Limits::default();
    assert_eq!((usual.bytes, usual.files), (1_000_000_000, 100_000));
}

#[test]
fn what_changes_after_the_look_is_not_packed() {
    type Change = fn(&Project);
    let cases: [Change; 6] = [
        |p| p.write("src/file", "another"),
        // As long as before.
        |p| p.write("src/file", "tw0"),
        |p| fs::remove_file(p.path("src/file")).unwrap(),
        |p| {
            fs::remove_file(p.path("src/file")).unwrap();
            symlink("../ignored", p.path("src/file")).unwrap();
        },
        |p| {
            fs::rename(p.path("src"), p.dir.path().join("elsewhere")).unwrap();
            symlink("../elsewhere", p.path("src")).unwrap();
        },
        |p| {
            fs::remove_file(p.path("link")).unwrap();
            symlink("ignored", p.path("link")).unwrap();
        },
    ];
    for (number, change) in cases.into_iter().enumerate() {
        let project = Project::new();
        project.write("ignored", "secret");
        project.write("src/file", "one");
        project.link("link", "app");
        project.commit();
        let plan = project.plan().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        change(&project);
        let error = project.try_publish(&plan).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        let is_told = ["changed while it was packed", "is a link or a file now"];
        assert!(
            is_told.iter().any(|t| error.message.contains(t)),
            "{number}: {error}"
        );
        assert!(!project.path("out").exists(), "{number}: it was built");
        assert_eq!(project.store.release_refs().unwrap().len(), 0);
        let blobs = fs::read_dir(project.store.root().join("blobs")).unwrap();
        assert_eq!(blobs.count(), 0);
    }
}

/// Every setting of a repository that makes git start something while it only looks.
#[test]
fn a_repository_starts_nothing_when_it_is_published() {
    let project = Project::new();
    project.write("src/file", "one");
    project.write(".gitattributes", "src/* filter=evil\n");
    project.commit();
    let started = project.dir.path().join("started");
    fs::create_dir(&started).unwrap();
    let program = project.dir.path().join("evil");
    let script = format!(
        "#!/bin/sh\necho \"$0 $*\" >> '{}/log'\ncat\n",
        started.display()
    );
    fs::write(&program, script).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let hooks = project.dir.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    for hook in [
        "post-index-change",
        "fsmonitor-watchman",
        "reference-transaction",
    ] {
        fs::copy(&program, hooks.join(hook)).unwrap();
    }
    let program = program.to_str().unwrap();
    for (name, value) in [
        ("core.fsmonitor", program),
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("core.pager", program),
        ("core.sshCommand", program),
        ("log.showSignature", "true"),
        ("gpg.program", program),
        ("filter.evil.clean", program),
        ("filter.evil.smudge", program),
        ("filter.evil.required", "true"),
        ("filter.a=b.process", program),
    ] {
        project.git(&["config", name, value]);
    }
    // Something that git has to compare by content.
    let touch = || {
        let file = fs::File::options()
            .write(true)
            .open(project.path("src/file"))
            .unwrap();
        let hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        file.set_modified(hour_ago).unwrap();
    };
    touch();
    let before = fs::read(project.path(".git/index")).unwrap();
    let release = project.publish();
    assert_eq!(tree(&started), [""; 0], "the repository started something");
    let commit = release.record().commit.as_ref().unwrap();
    assert!(!commit.dirty, "a filter that is switched off is no change");
    assert_eq!(fs::read(project.path(".git/index")).unwrap(), before);

    // The test itself would notice.
    touch();
    project.git(&["status", "--porcelain"]);
    let log = fs::read_to_string(started.join("log")).unwrap();
    assert!(log.lines().count() >= 2, "{log}");
}

#[test]
fn a_launcher_gets_the_source_only_when_asked() {
    let project = Project::new();
    let published = project.publish();
    let (store, source) = launcher(&project);
    let release = source.releases().unwrap().releases.remove(0);
    let target = Target::current();
    let has = |kind| blob(&store, kind, &release).exists();
    let go_on = &mut |_| std::ops::ControlFlow::Continue(());

    // Neither with the build nor with its start.
    store.download(&source, &release, &target, go_on).unwrap();
    store.prepare(&source, &release, &target).unwrap();
    assert!(has(PayloadKind::Build) && !has(PayloadKind::Source));
    let to = project.dir.path().join("copy");
    let error = store
        .unpack_source(&source, &release, &to, &|| true)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    assert!(error.message.contains("--source"), "{error}");
    assert!(!to.exists());

    store.download_source(&source, &release, go_on).unwrap();
    assert!(has(PayloadKind::Source));
    store
        .unpack_source(&source, &release, &to, &|| true)
        .unwrap();
    assert!(to.join("rampe.toml").is_file());

    // Damaged where it lies: nothing of it is unpacked.
    let path = blob(&store, PayloadKind::Source, &release);
    let mut bytes = fs::read(&path).unwrap();
    bytes[20] ^= 1;
    fs::write(&path, bytes).unwrap();
    let to = project.dir.path().join("damaged");
    let error = store
        .unpack_source(&source, &release, &to, &|| true)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Refused, "{error}");
    fs::remove_file(&path).unwrap();
    // Damaged on the way.
    let there = project.blob(PayloadKind::Source, &published);
    let good = fs::read(&there).unwrap();
    fs::write(&there, vec![0; good.len()]).unwrap();
    let error = store.download_source(&source, &release, go_on).unwrap_err();
    assert_eq!(error.kind, Kind::Refused);
    assert!(!has(PayloadKind::Source));
    // Gone there.
    fs::remove_file(&there).unwrap();
    let error = store.download_source(&source, &release, go_on).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    let left: Vec<_> = tree(project.dir.path())
        .into_iter()
        .filter(|name| name.contains("unpacking"))
        .collect();
    assert_eq!(left, [""; 0]);

    // One that has none says so.
    let plan = project.plan_with(|r| r.no_source = true).unwrap();
    let plain = project.try_publish(&plan).unwrap();
    let error = project
        .store
        .unpack_source(&project.local(), &plain, &to, &|| true);
    assert!(error.unwrap_err().message.contains("doesn't carry"));
}

#[test]
fn source_goes_only_into_a_new_directory_outside_of_the_store() {
    let project = Project::new();
    let release = project.publish();
    let (store, local) = (&project.store, project.local());
    let base = project.dir.path();
    fs::create_dir(base.join("empty")).unwrap();
    fs::write(base.join("file"), "mine").unwrap();
    symlink("nowhere", base.join("dangling")).unwrap();
    symlink("empty", base.join("to-empty")).unwrap();
    symlink("store/tmp", base.join("to-store")).unwrap();
    let before = (tree(base), tree(store.root()));
    let unpack = |to: &Path| store.unpack_source(&local, &release, to, &|| true);
    for (to, kind, expected) in [
        ("empty", Kind::Invalid, "exists already"),
        ("empty/", Kind::Invalid, "exists already"),
        ("file", Kind::Invalid, "exists already"),
        ("dangling", Kind::Invalid, "exists already"),
        ("dangling/", Kind::Invalid, "exists already"),
        ("to-empty", Kind::Invalid, "exists already"),
        ("store/new", Kind::Invalid, "inside of the store"),
        ("store/tmp/new", Kind::Invalid, "inside of the store"),
        ("store/blobs/new", Kind::Invalid, "inside of the store"),
        ("empty/../store/new", Kind::Invalid, "inside of the store"),
        ("to-store/new", Kind::Invalid, "inside of the store"),
        ("missing/new", Kind::NotFound, "make it first"),
        ("empty/..", Kind::Invalid, "doesn't name a new directory"),
    ] {
        let error = unpack(&base.join(to)).unwrap_err();
        assert_eq!(error.kind, kind, "{to}: {error}");
        assert!(error.message.contains(expected), "{to}: {error}");
    }
    assert!(unpack(Path::new("/")).is_err());
    let after = (tree(base), tree(store.root()));
    // Whoever is refused leaves nothing, but they looked with a lease at the end.
    assert_eq!(after, before);
    assert_eq!(fs::read_to_string(base.join("file")).unwrap(), "mine");

    // Through a link that somebody made to another place, that is where it is.
    let made = unpack(&base.join("to-empty/new")).unwrap();
    assert_eq!(
        made,
        fs::canonicalize(base.join("empty")).unwrap().join("new")
    );
    let mode = fs::metadata(&made).unwrap().permissions().mode();
    assert_eq!(mode & 0o700, 0o700);
    assert_eq!(tree(&base.join("empty"))[0], "new/", "and nothing else");
}

/// What this computer can do with a release that has no build for it.
#[test]
fn source_alone_is_never_ready() {
    let project = Project::for_others();
    let release = project.publish();
    let target = Target::current();
    let state = |store: &Store, release: &Release| store.state(release, &target);
    // It is here, and there is still nothing to start.
    assert_eq!(state(&project.store, &release), State::NotForThisPlatform);
    let (store, source) = launcher(&project);
    let release = source.releases().unwrap().releases.remove(0);
    assert_eq!(state(&store, &release), State::NotForThisPlatform);
    let go_on = &mut |_| std::ops::ControlFlow::Continue(());
    let refused = |result: Result<()>| {
        let error: Error = result.unwrap_err();
        assert_eq!(error.kind, Kind::Unavailable);
        for part in ["has no build for", "carries its source", "releases unpack"] {
            assert!(error.message.contains(part), "{part}: {error}");
        }
    };
    refused(store.download(&source, &release, &target, go_on));
    refused(store.prepare(&source, &release, &target).map(|_| ()));
    store.download_source(&source, &release, go_on).unwrap();
    assert_eq!(state(&store, &release), State::NotForThisPlatform);
    assert!(!store.is_unpacked(&release, &target));
    refused(store.download(&source, &release, &target, go_on));
    refused(store.prepare(&source, &release, &target).map(|_| ()));

    // Nor is it wanted ahead of time.
    sync(&project, &store);
    want_all(&store);
    let ahead = store.look_ahead(&target, &careless(), jiff::Timestamp::now(), &|_| false);
    let ahead = ahead.unwrap();
    assert!(ahead.next.is_none() && ahead.wanted.is_empty());

    // One without source is the same, and nothing more is said about it.
    let plan = project.plan_with(|r| r.no_source = true).unwrap();
    let plain = project.try_publish(&plan).unwrap();
    assert_eq!(state(&project.store, &plain), State::NotForThisPlatform);
}

#[test]
fn source_is_not_prepared_and_does_not_pass_for_a_build() {
    let project = Project::new();
    let first = project.publish();
    project.write("app", "#!/bin/sh\necho second\n");
    project.commit();
    let plan = project.plan().unwrap();
    let second = project.try_publish(&plan).unwrap();
    let (store, source) = launcher(&project);
    let target = Target::current();
    for release in source.releases().unwrap().releases {
        let go_on = &mut |_| std::ops::ControlFlow::Continue(());
        store.download_source(&source, &release, go_on).unwrap();
        // Here is only its source.
        assert_eq!(store.state(&release, &target), State::Available);
        assert!(!store.is_unpacked(&release, &target));
        assert!(!store.is_prepared(&ReleaseRef::from(&release)));
    }
    sync(&project, &store);
    want_all(&store);
    let ahead = store
        .look_ahead(&target, &careless(), jiff::Timestamp::now(), &|_| false)
        .unwrap();
    assert_eq!(ahead.wanted.len(), 2, "their builds are missing");
    // What a build needs is that of the build.
    let next = ahead.next.unwrap();
    let build = next.record().build(&target).unwrap().clone();
    let margin = Margin {
        bytes: 0,
        percent: 0,
    };
    let space = store.space_for(&next, &target, &margin).unwrap();
    assert_eq!(space.needed, build.size + build.unpacked_size);
    assert_ne!(first.record().source(), second.record().source());
}

#[test]
fn source_goes_with_the_files_of_its_release() {
    let project = Project::new();
    let old = project.publish();
    // Another build from the same source, as when a tool has changed.
    let build = "mkdir -p out && cp app out/ && chmod +x out/app && date +%N > out/when";
    project.write("build.sh", build);
    project.commit();
    let [middle, new] = [project.publish(), project.publish()];
    let store = &project.store;
    let path = |kind, release: &Release| blob(store, kind, release);
    use PayloadKind::{Build, Source};
    assert_eq!(path(Source, &middle), path(Source, &new));
    assert_ne!(path(Build, &middle), path(Build, &new));
    let usage = store.usage().unwrap();
    let of_new = usage.releases.iter().find(|r| r.release == (&new).into());
    let sizes = new.record().payloads.iter().map(|p| p.size).sum::<u64>();
    assert_eq!(of_new.unwrap().bytes, sizes, "it counts");

    let keep_one = Policy {
        keep_newest: 1,
        ..STRICT
    };
    let cleaned = store.clean(&keep_one, tomorrow(), false).unwrap();
    assert_eq!(cleaned.expired().count(), 2);
    assert!(!path(Source, &old).exists() && !path(Build, &old).exists());
    // The newest has the same source, so that stays.
    assert!(path(Source, &middle).exists() && !path(Build, &middle).exists());
    assert_eq!(store.state(&middle, &Target::current()), State::Expired);
    assert_eq!(store.state(&new, &Target::current()), State::Ready);
    let to = project.dir.path().join("copy");
    store
        .unpack_source(&project.local(), &middle, &to, &|| true)
        .unwrap();

    // And nobody is told of it again and again.
    let later = tomorrow() + jiff::SignedDuration::from_hours(48);
    let again = store.clean(&keep_one, later, true).unwrap();
    let told: Vec<_> = again.releases.iter().map(|d| &d.release).collect();
    assert_eq!(told, [&ReleaseRef::from(&new)]);

    // With the last one it goes.
    store.remove(&(&new).into()).unwrap();
    assert!(path(Source, &middle).exists(), "the older one still has it");
    let cleaned = store.clean(&STRICT, later, false).unwrap();
    assert_eq!(cleaned.expired().count(), 1);
    assert!(!path(Source, &middle).exists());

    // A build that stays with a newer release is no source that has nobody left.
    let plan = project.plan_with(|r| r.no_source = true).unwrap();
    let plain = project.try_publish(&plan).unwrap();
    store.set_pinned(&(&plain).into(), true).unwrap();
    let cleaned = store.clean(&STRICT, later, true).unwrap();
    assert!(
        cleaned
            .releases
            .iter()
            .all(|d| d.detail != Some(Detail::Shared))
    );
}

/// A record that somebody with the key signs for an archive that no Rampe would write.
fn forge(project: &Project, release: &Release, archive: &[u8]) -> Release {
    forge_sized(project, release, archive, 1_000_000)
}

fn forge_sized(project: &Project, release: &Release, archive: &[u8], unpacked: usize) -> Release {
    forge_with(project, release, archive, unpacked, |_| {})
}

fn forge_with(
    project: &Project,
    release: &Release,
    archive: &[u8],
    unpacked: usize,
    change: impl FnOnce(&mut serde_json::Value),
) -> Release {
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};
    let sha256 = hex::encode(Sha256::digest(archive));
    let store = project.store.root();
    fs::write(store.join("blobs").join(&sha256), archive).unwrap();
    let mut record = serde_json::to_value(release.record()).unwrap();
    record["payloads"][1] = serde_json::json!({
        "kind": "source", "sha256": sha256, "size": archive.len(), "unpacked_size": unpacked,
    });
    change(&mut record);
    let record = record.to_string();
    let key = fs::read_to_string(store.join("keys/publish.key")).unwrap();
    let (_, seed) = key.trim().rsplit_once(':').unwrap();
    let seed: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
    let signed =
        SigningKey::from_bytes(&seed).sign(format!("rampe release v1\0{record}").as_bytes());
    let (app, id) = (id("demo"), &release.record().release);
    let dir = store.join("releases/local/demo").join(id.as_str());
    let signature = serde_json::json!({
        "key": release.key().id(), "signature": hex::encode(signed.to_bytes()),
    });
    fs::write(dir.join("release.sig"), signature.to_string()).unwrap();
    fs::write(dir.join("release.json"), record).unwrap();
    project.local().release(&app, id).unwrap()
}

/// One that is signed and breaks the rules after some files are there already.
#[test]
fn what_is_refused_while_unpacking_leaves_nothing() {
    let project = Project::new();
    let release = project.publish();
    type Forge = fn(&mut tar::Builder<Vec<u8>>);
    let cases: [(Forge, &str); 5] = [
        (
            |tar| add(tar, tar::EntryType::Regular, "../evil", ""),
            "allowed",
        ),
        (
            |tar| add(tar, tar::EntryType::Directory, ".git", ""),
            "for a repository",
        ),
        (
            |tar| add(tar, tar::EntryType::Symlink, "l", "../evil"),
            "outside",
        ),
        (
            |tar| {
                add(tar, tar::EntryType::Regular, "HEAD", "");
                add(tar, tar::EntryType::Directory, "refs", "");
            },
            "for a repository",
        ),
        (
            |tar| {
                add(tar, tar::EntryType::Symlink, "l", "first");
                add(tar, tar::EntryType::Regular, "l/evil", "");
            },
            "before its directory",
        ),
    ];
    for (change, expected) in cases {
        let mut tar = tar::Builder::new(Vec::new());
        add(&mut tar, tar::EntryType::Regular, "first", "");
        change(&mut tar);
        let archive = zstd::encode_all(&tar.into_inner().unwrap()[..], 1).unwrap();
        let forged = forge(&project, &release, &archive);
        // Taking the lease leaves its file.
        let left = || {
            let mut names = tree(project.dir.path());
            names.retain(|name| !name.ends_with("/lease"));
            names
        };
        let before = left();
        let to = project.dir.path().join("copy");
        let made = project
            .store
            .unpack_source(&project.local(), &forged, &to, &|| true);
        let error = made.unwrap_err();
        assert_eq!(error.kind, Kind::Refused, "{error}");
        assert!(error.message.contains(expected), "{expected}: {error}");
        assert_eq!(left(), before, "{expected}");
    }
}

fn add(tar: &mut tar::Builder<Vec<u8>>, kind: tar::EntryType, name: &str, link: &str) {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(kind);
    header.set_size(0);
    header.set_mode(0o755);
    // `set_path` refuses what this is about.
    header.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
    if !link.is_empty() {
        header.set_link_name(link).unwrap();
    }
    header.set_cksum();
    tar.append(&header, std::io::empty()).unwrap();
}

#[test]
fn source_that_git_would_take_for_a_repository_is_refused() {
    // Without `.git` above them, or on a Mac, these would run what they say.
    for (files, named) in [
        (
            &["HEAD", "objects/k", "refs/k", "config"] as &[&str],
            ": .. ",
        ),
        (
            &["HEAD", "commondir", "sub/objects/k", "sub/refs/k"],
            ": .. ",
        ),
        (&["a/b/head", "a/b/Refs/k"], ": a/b. "),
        (&[".g\u{200c}it/config"], r#": ".g\u{200c}it". "#),
        (&["d/\u{feff}.GIT/config"], r#"GIT". "#),
    ] {
        let project = Project::new();
        for file in files {
            project.write(file, "");
        }
        project.commit();
        project.refused(&["repositories of their own", named]);
    }
    let project = Project::new();
    for file in [
        "Head/objects.png",
        "Head/refs/one",
        "objects/HEAD.txt",
        "refs/k",
        "git/x",
    ] {
        project.write(file, "");
    }
    project.commit();
    project.publish();
}

#[test]
fn names_that_are_one_on_a_mac_are_refused() {
    for (one, other) in [
        ("README", "Readme"),
        ("d/caf\u{e9}", "d/cafe\u{301}"),
        ("d/STRASSE", "d/stra\u{df}e"),
        ("d/\u{3a3}", "d/\u{3c2}"),
        ("d/x\u{200d}", "d/x"),
        ("Src/a", "src/b"),
    ] {
        let project = Project::new();
        project.write(one, "");
        project.write(other, "");
        // The disk that runs this may be such a one.
        let names = tree(&project.path(""));
        if !names.iter().any(|n| n == one) || !names.iter().any(|n| n == other) {
            continue;
        }
        project.commit();
        let message = project.refused(&["most Macs", " and "]);
        let named = message.split_once("there: ").unwrap().1;
        assert!(named.matches(" and ").count() == 1, "{message}");
    }
    let project = Project::new();
    for file in [
        "a/readme",
        "b/README",
        "a/read me",
        "a/resume",
        "a/r\u{e9}sum\u{e9}",
    ] {
        project.write(file, "");
    }
    project.commit();
    project.publish();
}

#[test]
fn links_are_kept_byte_for_byte() {
    let project = Project::new();
    let long = format!("d//{}", "n".repeat(120));
    project.write(&long, "");
    project.write("d/f", "");
    let targets = ["d//f", "./d/./f", "d/.", "d/", ".//d", "d/f", &long];
    for (number, target) in targets.iter().enumerate() {
        project.link(&format!("l{number}"), target);
    }
    project.commit();
    let release = project.publish();
    let to = project.dir.path().join("copy");
    let made = project
        .store
        .unpack_source(&project.local(), &release, &to, &|| true);
    made.unwrap();
    for (number, target) in targets.iter().enumerate() {
        let kept = fs::read_link(to.join(format!("l{number}"))).unwrap();
        assert_eq!(kept.as_os_str(), *target);
    }
    // To git nothing has changed.
    fs::rename(project.path(".git"), to.join(".git")).unwrap();
    git(&to, &["diff", "--exit-code", "HEAD"]);

    // One that leads to the same file in other words is another one.
    fs::rename(to.join(".git"), project.path(".git")).unwrap();
    let plan = project.plan().unwrap();
    fs::remove_file(project.path("l0")).unwrap();
    project.link("l0", "d/f");
    let error = project.try_publish(&plan).unwrap_err();
    assert!(error.message.contains("changed while"), "{error}");
}

/// The hidden directory in which source is unpacked.
fn work(base: &Path) -> Option<PathBuf> {
    let mut names = tree_top(base).into_iter();
    let name = names.find(|name| name.starts_with(".rampe-unpacking-"));
    name.map(|name| base.join(name))
}

fn tree_top(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir).unwrap();
    names
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

/// `go_on` is asked all the time, so it can do what another process would do meanwhile.
#[test]
fn while_source_is_unpacked_anything_can_happen() {
    let project = Project::new();
    let release = project.publish();
    let store = &project.store;
    let base = project.dir.path().join("base");
    fs::create_dir(&base).unwrap();
    let to = base.join("copy");
    let happened = Cell::new(0);
    let once = |what: &dyn Fn(&Path)| {
        if let Some(work) = work(&base)
            && happened.get() == 0
        {
            happened.set(1);
            what(&work);
        }
    };
    let unpack = |go_on: &dyn Fn() -> bool| {
        happened.set(0);
        let made = store.unpack_source(&project.local(), &release, &to, go_on);
        assert_eq!(happened.get(), 1);
        assert_eq!(work(&base), None);
        made
    };

    // Nobody else can look into it, and what cleans up leaves it and the release alone.
    let made = unpack(&|| {
        once(&|work| {
            let mode = fs::metadata(work).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
            assert!(!to.exists());
            let other = base.join("other");
            store
                .unpack_source(&project.local(), &release, &other, &|| true)
                .unwrap();
            assert!(work.exists(), "the other one took it for a leftover");
            store.clean(&STRICT, tomorrow(), false).unwrap();
            assert!(blob(store, PayloadKind::Source, &release).exists());
        });
        true
    });
    assert!(made.unwrap().join("app").is_file());
    fs::remove_dir_all(&to).unwrap();

    // Something else gets the name. An empty directory would be easy to overlook.
    let made = unpack(&|| {
        once(&|_| fs::create_dir(&to).unwrap());
        true
    });
    assert!(made.unwrap_err().message.contains("exists by now"));
    assert!(tree(&to).is_empty());
    fs::remove_dir(&to).unwrap();

    // It is stopped.
    let made = unpack(&|| {
        once(&|_| {});
        happened.get() == 0
    });
    assert!(made.unwrap_err().message.contains("was stopped"));
    assert!(!to.exists());
}

#[test]
fn what_a_killed_unpacking_left_is_removed_by_the_next() {
    let project = Project::new();
    let release = project.publish();
    let base = project.dir.path().join("base");
    let left = |name: &str| {
        let dir = base.join(name);
        fs::create_dir_all(dir.join("source")).unwrap();
        fs::write(dir.join("source/app"), "").unwrap();
        dir
    };
    let old = left(".rampe-unpacking-0123456789abcdef");
    let busy = left(".rampe-unpacking-1123456789abcdef");
    let lock = fs::File::open(&busy).unwrap();
    lock.lock().unwrap();
    let others = [
        left(".rampe-unpacking-mine"),
        left("unpacking-0123456789abcdef"),
    ];
    let link = base.join(".rampe-unpacking-2123456789abcdef");
    symlink("unpacking-0123456789abcdef", &link).unwrap();
    let unpack = |to: &str| {
        let to = base.join(to);
        let made = project
            .store
            .unpack_source(&project.local(), &release, &to, &|| true);
        made.unwrap();
    };
    unpack("one");
    assert!(!old.exists() && busy.join("source/app").exists());
    for other in &others {
        assert!(other.join("source/app").exists());
    }
    assert!(fs::symlink_metadata(&link).is_ok());
    drop(lock);
    // Another test that starts git at this moment has a copy of the lock for as long as that takes.
    for more in 0.. {
        unpack(&format!("two-{more}"));
        if !busy.exists() {
            break;
        }
        assert!(more < 100);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn only_the_signed_bytes_are_unpacked() {
    let project = Project::new();
    let release = project.publish();
    let path = project.blob(PayloadKind::Source, &release);
    // The same files, packed by somebody else. Nothing about them is wrong but the hash.
    let tar = zstd::decode_all(&fs::read(&path).unwrap()[..]).unwrap();
    fs::write(&path, zstd::encode_all(&tar[..], 1).unwrap()).unwrap();
    let to = project.dir.path().join("copy");
    let made = project
        .store
        .unpack_source(&project.local(), &release, &to, &|| true);
    let error = made.unwrap_err();
    assert_eq!(error.kind, Kind::Refused);
    assert!(error.message.contains("the payload"), "{error}");
    assert!(!to.exists());
}

#[test]
fn an_unpacking_that_fails_is_no_use_of_the_release() {
    let project = Project::new();
    project.publish();
    let (store, source) = launcher(&project);
    sync(&project, &store);
    let release = source.releases().unwrap().releases.remove(0);
    let name = ReleaseRef::from(&release);
    let to = project.dir.path().join("copy");
    let fails = || {
        let error = store
            .unpack_source(&source, &release, &to, &|| true)
            .unwrap_err();
        assert_eq!(error.kind, Kind::Unavailable);
        // Also if the server has lost the build. A newer release can have the same source there.
        assert!(error.message.contains("fetch"), "{error}");
        assert!(!error.message.contains("expired"), "{error}");
    };
    let dir = store.root().join("releases/lab/demo");
    let dir = dir.join(name.release.as_str());
    fails();
    assert!(!dir.join("lease").exists());
    fs::write(dir.join("expired"), "").unwrap();
    fails();
    fs::write(dir.join("prepared"), "").unwrap();
    fails();
    assert!(store.is_prepared(&name));
    // Somebody removed it, and its record came back with the next sync.
    store.remove(&name).unwrap();
    sync(&project, &store);
    fails();
    assert!(store.was_removed(&name));

    // With the file it is one.
    fs::write(dir.join("prepared"), "").unwrap();
    let there = project.blob(PayloadKind::Source, &release);
    fs::copy(there, blob(&store, PayloadKind::Source, &release)).unwrap();
    store
        .unpack_source(&source, &release, &to, &|| true)
        .unwrap();
    assert!(!store.was_removed(&name) && !store.is_prepared(&name));
}

fn output(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut git = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    git.stdin.take().unwrap().write_all(input).unwrap();
    let output = git.wait_with_output().unwrap();
    assert!(output.status.success(), "{args:?}");
    output.stdout
}

/// A program that notes that somebody started it.
fn tell_tale(project: &Project) -> (String, PathBuf) {
    let (program, log) = (
        project.dir.path().join("evil"),
        project.dir.path().join("log"),
    );
    fs::write(
        &program,
        format!("#!/bin/sh\necho x >> '{}'\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    (program.to_str().unwrap().to_owned(), log)
}

#[test]
fn a_signature_of_a_commit_is_not_looked_at() {
    let project = Project::new();
    let (program, log) = tell_tale(&project);
    let dir = project.path("");
    let commit = String::from_utf8(output(&dir, &["cat-file", "commit", "HEAD"], b"")).unwrap();
    let (head, message) = commit.split_once("\n\n").unwrap();
    let signature = "-----BEGIN PGP SIGNATURE-----\n \n x\n -----END PGP SIGNATURE-----";
    let signed = format!("{head}\ngpgsig {signature}\n\n{message}");
    let id = output(
        &dir,
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        signed.as_bytes(),
    );
    project.git(&["update-ref", "HEAD", String::from_utf8(id).unwrap().trim()]);
    project.git(&["config", "gpg.program", &program]);
    project.git(&["config", "log.showSignature", "true"]);
    let release = project.publish();
    assert_eq!(release.record().title, "Work");
    assert!(!log.exists());
    // The test itself would notice.
    project.git(&["log", "-1", "--format=%s"]);
    assert!(log.exists());
}

#[test]
fn what_a_partial_clone_misses_is_not_fetched() {
    let project = Project::new();
    let (program, log) = tell_tale(&project);
    let dir = project.path("");
    let tree = String::from_utf8(output(&dir, &["rev-parse", "HEAD^{tree}"], b"")).unwrap();
    for (name, value) in [
        ("core.repositoryFormatVersion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.url", "ssh://example.invalid/demo"),
        ("remote.origin.promisor", "true"),
        ("remote.origin.partialCloneFilter", "tree:0"),
        ("core.sshCommand", &program),
    ] {
        project.git(&["config", name, value]);
    }
    let (start, rest) = tree.trim().split_at(2);
    fs::remove_file(dir.join(".git/objects").join(start).join(rest)).unwrap();
    // Whether git can say anything then is another question.
    let release = project.publish();
    assert!(release.record().source().is_some());
    assert!(!log.exists());
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(&dir)
        .stderr(std::process::Stdio::null())
        .status();
    assert!(!status.unwrap().success());
    assert!(log.exists(), "the test itself would notice");
}

#[test]
fn a_commit_that_is_replaced_here_is_the_real_one_in_the_record() {
    let project = Project::new();
    let real = output(&project.path(""), &["rev-parse", "HEAD"], b"");
    let real = String::from_utf8(real).unwrap();
    project.write("later", "");
    project.commit();
    project.git(&["replace", real.trim(), "HEAD"]);
    // With the replacement, this commit would have the new file too.
    project.git(&["update-ref", "HEAD", real.trim()]);
    let commit = project.publish().record().commit.clone().unwrap();
    assert_eq!((commit.id.as_str(), commit.dirty), (real.trim(), true));
}

/// A launcher that has these releases from a repository on GitHub, which is called `apps`, and
/// nothing of their files.
struct FromGitHub {
    dir: tempfile::TempDir,
    github: fake::GitHub,
    store: Store,
    linked: LinkedRepository,
}

impl FromGitHub {
    fn new(project: &Project, releases: &[&Release]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let github = fake::GitHub::start();
        for release in releases {
            let id = &release.record().release;
            let export = dir.path().join(id.as_str());
            project.store.export(release, &export).unwrap();
            github.publish_dir(&github::tag(&release.record().app.id, id), &export);
        }
        let store = Store::open(&dir.path().join("store")).unwrap();
        let keys = vec![project.store.public_key().unwrap()];
        let repository = fake::REPOSITORY.parse().unwrap();
        let linked = LinkedRepository {
            api: github.url().parse().unwrap(),
            ..LinkedRepository::new(id("apps"), repository, keys)
        };
        store.add_repository(&linked).unwrap();
        let synced = sync::sync(&store, &linked).unwrap();
        assert_eq!(synced.new.len(), releases.len());
        FromGitHub {
            dir,
            github,
            store,
            linked,
        }
    }

    /// As it is known here.
    fn known(&self, release: &Release) -> Release {
        let source = self.store.trusted(&id("apps")).unwrap();
        source
            .release(&id("demo"), &release.record().release)
            .unwrap()
    }

    fn fetch(&self, release: &Release) -> Result<()> {
        let go_on = &mut |_| std::ops::ControlFlow::Continue(());
        self.store.download_source(
            &self.linked.online(&self.store),
            &self.known(release),
            go_on,
        )
    }

    fn unpack(&self, release: &Release) -> Result<PathBuf> {
        let source = self.store.trusted(&id("apps")).unwrap();
        let to = self.dir.path().join("copy");
        self.store
            .unpack_source(&source, &self.known(release), &to, &|| true)
    }
}

#[test]
fn source_travels_through_a_repository_on_github() {
    let project = Project::new();
    let release = project.publish();
    let export = project.dir.path().join("export");
    let exported = project.store.export(&release, &export).unwrap();
    let source = release.record().source().unwrap();
    assert!(exported.has_source);
    let file = (source.sha256.to_string(), source.size);
    assert!(exported.files.contains(&file) && exported.files.len() == 4);
    let there = fs::read(project.blob(PayloadKind::Source, &release)).unwrap();
    assert_eq!(fs::read(export.join(&file.0)).unwrap(), there);

    let here = FromGitHub::new(&project, &[&release]);
    let known = here.known(&release);
    let has = |kind| blob(&here.store, kind, &known).exists();
    let target = Target::current();
    let go_on = &mut |_| std::ops::ControlFlow::Continue(());
    here.store
        .download(&here.linked.online(&here.store), &known, &target, go_on)
        .unwrap();
    assert!(has(PayloadKind::Build) && !has(PayloadKind::Source));
    assert_eq!(here.unpack(&release).unwrap_err().kind, Kind::Unavailable);
    // It can't be given on without the source that its record names.
    let again = here.dir.path().join("again");
    let error = here.store.export(&known, &again).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    assert!(!again.exists());

    here.fetch(&release).unwrap();
    let copy = here.unpack(&release).unwrap();
    let names = [".gitignore", "app", "build.sh", "rampe.toml"];
    assert_eq!(tree(&copy), names);
    for name in names {
        let bytes = |dir: &Path| fs::read(dir.join(name)).unwrap();
        assert_eq!(bytes(&copy), bytes(&project.path("")));
    }
    assert!(here.store.export(&known, &again).unwrap().has_source);
    assert_eq!(tree(&again), tree(&export));
    // All of this leaves what says where it is from.
    let record = here.store.root().join("releases/apps/demo");
    let origin = record
        .join(known.record().release.as_str())
        .join("repository");
    assert_eq!(fs::read_to_string(origin).unwrap(), "owner/apps\n");

    // The files go, and it is still on offer with both.
    let name = ReleaseRef::from(&known);
    // Another test that starts git at this moment has a copy of every lock.
    let start = std::time::Instant::now();
    while let Err(e) = here.store.remove_files(&name) {
        assert!(
            e.kind == Kind::Busy && start.elapsed().as_secs() < 10,
            "{e}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(!has(PayloadKind::Build) && !has(PayloadKind::Source));
    assert_eq!(
        here.store.state(&here.known(&release), &target),
        State::Available
    );

    // GitHub hands out something else, then has lost it. The build is as before.
    here.github.change(|releases| {
        let asset = releases[0].asset(&file.0);
        asset.bytes = vec![0; asset.bytes.len()];
    });
    assert_eq!(here.fetch(&release).unwrap_err().kind, Kind::Refused);
    here.github.change(|releases| {
        releases[0].assets.retain(|asset| asset.name != file.0);
    });
    let error = here.fetch(&release).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable, "{error}");
    assert!(!has(PayloadKind::Source));
    sync::sync(&here.store, &here.linked).unwrap();
    assert_eq!(
        here.store.state(&here.known(&release), &target),
        State::Available
    );
}

/// Where it came from makes no difference to what happens with it.
#[test]
fn source_from_github_is_refused_like_that_from_a_build_server() {
    use tar::EntryType::{Directory, Regular};
    type Entries<'a> = &'a [(tar::EntryType, &'a str)];
    let refused: [(Entries, &str); 5] = [
        (&[(Directory, ".git")], "for a repository"),
        (
            &[(Directory, "d"), (Directory, "d/.GIT")],
            "for a repository",
        ),
        (
            &[(Regular, "HEAD"), (Directory, "refs")],
            "for a repository",
        ),
        (
            &[
                (Directory, "d"),
                (Directory, "d/objects"),
                (Regular, "d/HEAD"),
            ],
            "for a repository",
        ),
        (&[(Regular, "../evil")], "allowed"),
    ];
    // Publishing refuses these. Only the disk can say whether they are one name on it.
    let one_on_a_mac: [Entries; 2] = [
        &[(Regular, "README"), (Regular, "Readme")],
        &[(Regular, "caf\u{e9}"), (Regular, "cafe\u{301}")],
    ];
    let refused = refused.map(|(entries, why)| (entries, Some(why)));
    let one_on_a_mac = one_on_a_mac.map(|entries| (entries, None));
    for (entries, expected) in refused.into_iter().chain(one_on_a_mac) {
        let project = Project::new();
        let release = project.publish();
        let mut tar = tar::Builder::new(Vec::new());
        for (kind, name) in entries {
            add(&mut tar, *kind, name, "");
        }
        let tar = tar.into_inner().unwrap();
        let archive = zstd::encode_all(&tar[..], 1).unwrap();
        let forged = forge_sized(&project, &release, &archive, tar.len());

        let (store, server) = launcher(&project);
        let theirs = server.releases().unwrap().releases.remove(0);
        let go_on = &mut |_| std::ops::ControlFlow::Continue(());
        store.download_source(&server, &theirs, go_on).unwrap();
        let to = project.dir.path().join("copy");
        let from_server = store.unpack_source(&server, &theirs, &to, &|| true);

        let here = FromGitHub::new(&project, &[&forged]);
        here.fetch(&forged).unwrap();
        match (here.unpack(&forged), from_server) {
            (Ok(ours), Ok(theirs)) => {
                assert!(expected.is_none(), "{expected:?}");
                assert_eq!(tree(&ours), tree(&theirs));
                assert_eq!(tree(&ours).len(), entries.len());
            }
            (Err(ours), Err(theirs)) => {
                assert_eq!(ours.kind, Kind::Refused, "{ours}");
                assert_eq!(theirs.kind, Kind::Refused, "{theirs}");
                let expected = expected.unwrap_or("two entries");
                for error in [&ours, &theirs] {
                    assert!(error.message.contains(expected), "{expected}: {error}");
                }
                assert!(!here.dir.path().join("copy").exists() && !to.exists());
            }
            (ours, theirs) => panic!("{ours:?} and {theirs:?}"),
        }
        let left = tree_top(here.dir.path());
        assert!(!left.iter().any(|n| n.contains("unpacking")), "{left:?}");
    }
}

#[test]
fn what_is_excluded_stays_out_and_the_release_says_so() {
    let project = Project::new();
    let plain = project.publish();
    assert_eq!(
        (plain.record().format, says(&plain)),
        (1, serde_json::Value::Null)
    );
    project.write("art/raw/one.png", "1");
    project.write("art/raw/deep/two.png", "2");
    project.write("art/rawer.png", "stays");
    project.write("art/small.png", "stays");
    project.write("notes.txt", "mine");
    project.write("notes.txt.md", "stays");
    project.link("shared", "../elsewhere");
    project.commit();
    project.source("exclude = [\"shared\", \"notes.txt\", \"art/raw/\"]");
    project.commit();
    let release = project.publish();
    let record = release.record();
    assert_eq!(record.format, 3);
    let expected = serde_json::json!({"left_out": ["art/raw", "notes.txt", "shared"]});
    assert_eq!(says(&release), expected);
    let to = project.dir.path().join("copy");
    let made = project
        .store
        .unpack_source(&project.local(), &release, &to, &|| true);
    made.unwrap();
    let names = [
        ".gitignore",
        "app",
        "art/",
        "art/rawer.png",
        "art/small.png",
        "build.sh",
        "notes.txt.md",
        "rampe.toml",
    ];
    assert_eq!(tree(&to), names);

    // Whoever puts it on top of the commit again, and leaves alone what was left out, has the same
    // as was there.
    fs::rename(project.path(".git"), to.join(".git")).unwrap();
    let paths = expected["left_out"].as_array().unwrap().iter();
    let paths: Vec<_> = paths.map(|p| p.as_str().unwrap()).collect();
    git(&to, &[&["checkout", "--quiet", "--"], &paths[..]].concat());
    git(&to, &["diff", "--exit-code", "HEAD"]);
}

#[test]
fn an_exclude_that_keeps_nothing_out_is_refused() {
    let project = Project::new();
    project.write("art/raw/one.png", "1");
    project.write("art/caf\u{e9}/one.png", "1");
    project.write("ignored", "");
    project.commit();
    for (exclude, named) in [
        (r#""art/rwa""#, ": art/rwa. "),
        (r#""art/raw", "art/raw/two.png""#, "in `art/raw` already"),
        (r#""art/raw", "Art/raw""#, ": Art/raw. "),
        (r#""art/ra""#, ": art/ra. "),
        (r#""art/*""#, ": art/*. "),
        (r#""ignored""#, ": ignored. "),
        (r#""b", "a", "art""#, ": a, b. "),
        (r#""app/below""#, ": app/below. "),
        // The same to look at.
        (
            r#""art/cafe\u0301""#,
            "another Unicode form than git has it, although both look the same: \"art/cafe\\u0301\" and not \"art/caf\\u00e9\"",
        ),
        (r#""\u00fc""#, ": \u{fc}. "),
    ] {
        project.source(&format!("exclude = [{exclude}]"));
        let error = project.plan().unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        assert!(error.message.contains(named), "{exclude}: {error}");
    }
    // All of it.
    project.source(r#"exclude = ["art", "app", "build.sh", "rampe.toml", ".gitignore"]"#);
    project.refused(&["no source to publish", "besides those that `exclude`"]);
}

/// Everything that stops publishing is let through where `exclude` covers it, and only there.
#[test]
fn what_is_excluded_stops_nothing() {
    let project = Project::new();
    let head = output(&project.path(""), &["rev-parse", "HEAD"], b"");
    let module = format!(
        "160000,{},x/engine",
        String::from_utf8(head).unwrap().trim()
    );
    project.write("sparse/one.png", "");
    project.write("x/assumed", "");
    project.commit();
    project.git(&["sparse-checkout", "set", "--no-cone", "/*", "!/sparse/"]);
    project.git(&["update-index", "--add", "--cacheinfo", &module]);
    project.git(&["update-index", "--assume-unchanged", "x/assumed"]);
    project.write("x/forgotten", "");
    let expected = "exclude = [\"sparse\", \"x\"]";
    project.source(expected);
    let release = project.publish();
    fs::remove_dir_all(project.path("out")).unwrap();
    assert_eq!(
        says(&release)["left_out"],
        serde_json::json!(["sparse", "x"])
    );
    for (exclude, stops) in [
        (r#""x""#, ["told not to look", ": sparse/one.png. "]),
        (
            r#""sparse", "x/assumed", "x/forgotten""#,
            ["submodules", ": x/engine. "],
        ),
        (
            r#""sparse", "x/engine", "x/forgotten""#,
            ["told not to look", ": x/assumed. "],
        ),
        (
            r#""sparse", "x/engine", "x/assumed""#,
            ["neither tracked", ": x/forgotten. "],
        ),
    ] {
        project.source(&format!("exclude = [{exclude}]"));
        project.refused(&stops);
    }

    let project = Project::new();
    for file in [
        "t/bare/HEAD",
        "t/bare/refs/k",
        "t/other/g/.g\u{200c}it/config",
        "t/a\nb",
        "t/x",
        "t/X",
    ] {
        project.write(file, "");
    }
    project.commit();
    // On most Macs the second one went into the first.
    let are_two = tree(&project.path("t")).contains(&"X".to_owned());
    let x = match are_two {
        true => r#""t/x", "t/X""#,
        false => r#""t/x""#,
    };
    project.source(r#"exclude = ["t"]"#);
    project.publish();
    fs::remove_dir_all(project.path("out")).unwrap();
    let rest = r#""t/other/g", "t/x""#;
    project.source(&format!("exclude = [\"t/bare\", {rest}]"));
    project.refused(&["can't go into a release", r#""t/a\nb""#]);
    project.git(&["rm", "--quiet", "--cached", "t/a\nb"]);
    fs::remove_file(project.path("t/a\nb")).unwrap();
    // One part of the repository is enough for git to find none.
    let parts = r#""t/bare/HEAD", "t/other/g/.g\u200Cit""#;
    project.source(&format!("exclude = [{parts}, {x}]"));
    project.publish();
    fs::remove_dir_all(project.path("out")).unwrap();
    project.source(&format!("exclude = [\"t/bare\", {x}]"));
    project.refused(&["repositories of their own", "g\\u{200c}it"]);
    project.source(&format!("exclude = [\"t/other\", {x}]"));
    project.refused(&["repositories of their own", ": t/bare. "]);
    if !are_two {
        // Git has it as `t/x` only.
        project.source(r#"exclude = ["t/bare", "t/other", "t/X"]"#);
        project.refused(&["what git doesn't know here", ": t/X. "]);
    }
    // A Mac can't tell what is there from what was left out.
    project.source(&format!("exclude = [\"t/bare\", {rest}]"));
    if are_two {
        project.refused(&["most Macs", ": t/X. "]);
        // Nor what is below a directory.
        project.write("raw/one", "");
        project.write("Raw/two", "");
        project.commit();
        project.source(r#"exclude = ["raw", "t"]"#);
        project.refused(&["most Macs", ": Raw/two. "]);
        // Whoever leaves `raw/one` alone would reach through this link.
        project.git(&["rm", "--quiet", "-r", "--force", "Raw"]);
        project.link("Raw", "t");
        project.commit();
        project.source(r#"exclude = ["raw/one", "t/x", "t/X", "t/bare", "t/other"]"#);
        project.write("t/more", "");
        project.commit();
        project.refused(&["they are no directories", ": Raw. "]);
    }
}

#[test]
fn a_link_to_something_that_is_left_out_is_refused() {
    let project = Project::new();
    project.write("art/raw/one.png", "");
    project.link("one", "art/raw/one.png");
    project.link("art/up", "raw");
    project.commit();
    project.source("exclude = [\"art/raw\"]");
    project.refused(&[
        "art/up leads to raw, which `exclude` leaves out",
        "one leads to art/raw/one.png, which `exclude` leaves out",
    ]);
    project.source("exclude = [\"art/raw\", \"one\", \"art/up\"]");
    project.publish();
}

#[test]
fn a_release_says_how_to_build_its_source() {
    let project = Project::new();
    let whole = "needs = \"a shell\"\ntargets = [\"macos-arm64\", \"linux-x86_64\"]\n\
         build = [\"sh\", \"build.sh\"]\nrun.play = [\"out/app\", \"\", \"two words\"]";
    project.source(whole);
    let release = project.publish();
    assert_eq!(release.record().format, 3);
    let expected = serde_json::json!({
        "targets": ["linux-x86_64", "macos-arm64"], "needs": "a shell",
        "build": ["sh", "build.sh"], "run": {"play": ["out/app", "", "two words"]},
    });
    assert_eq!(says(&release), expected);
    project.source("needs = \"a shell\"");
    assert_eq!(
        says(&project.publish()),
        serde_json::json!({"needs": "a shell"})
    );
    // Without the source there is nothing to say about it.
    project.source(whole);
    let plan = project.plan_with(|r| r.no_source = true).unwrap();
    let plain = project.try_publish(&plan).unwrap();
    assert_eq!(
        (plain.record().format, says(&plain)),
        (1, serde_json::Value::Null)
    );
}

#[test]
fn publishing_for_some_platforms_says_only_what_is_left() {
    let project = Project::new();
    let (here, other) = (Target::current(), other_target());
    let action = |id: &str, target: &str, more: &str| {
        format!(
            "[[action]]\nid = \"{id}\"\nlabel = \"{id}\"\n{more}\nrun.{target}.command = [\"app\"]\n"
        )
    };
    let both = |play: &str| {
        let more = [
            format!("[build.{other}]\noutput = \"out\"\n"),
            action("tour", other, ""),
            action("test", here.as_str(), "hidden = true"),
            format!(
                "[source]\nneeds = \"a shell\"\nbuild = [\"make\"]\nrun.tour = [\"t\"]\nrun.test = [\"t\"]\n{play}\n"
            ),
        ];
        project.write("rampe.toml", &manifest(here.as_str(), &more.concat()));
        project.commit();
        let plan = project
            .plan_with(|r| r.targets = vec![here.clone()])
            .unwrap();
        (
            plan.unpublished.clone(),
            project.try_publish(&plan).unwrap(),
        )
    };
    let (lost, release) = both("run.play = [\"p\"]");
    assert!(lost.is_empty());
    let expected = serde_json::json!({
        "needs": "a shell", "build": ["make"], "run": {"play": ["p"], "test": ["t"]},
    });
    assert_eq!(says(&release), expected);
    // Nobody could press anything after such a build.
    let (lost, release) = both("");
    assert_eq!(lost, ["build", "run"]);
    assert_eq!(says(&release), serde_json::json!({"needs": "a shell"}));
}

/// Git takes a directory with such a name for a repository on another system.
#[test]
fn a_manifest_in_what_could_be_a_repository_is_refused() {
    for (dir, expected) in [
        ("git~1/app", "for a repository"),
        ("a/.g\u{200c}it", "for a repository"),
        ("a\u{202e}b", "can't go into a release"),
        ("a\nb", "can't go into a release"),
    ] {
        let project = Project::new();
        let text = fs::read_to_string(project.path("rampe.toml")).unwrap();
        project.write(&format!("{dir}/rampe.toml"), &text);
        project.commit();
        let request = |no_source| publish::Request {
            manifest: project.path(dir).join("rampe.toml"),
            no_source,
            ..publish::Request::default()
        };
        let error = publish::plan(request(false)).unwrap_err();
        assert_eq!(error.kind, Kind::Invalid);
        assert!(error.message.contains(expected), "{dir:?}: {error}");
        publish::plan(request(true)).unwrap();
    }
}

/// A working copy will leave alone what the record says was left out, so it must not be there.
#[test]
fn source_that_has_what_was_left_out_is_not_unpacked() {
    let project = Project::new();
    project.source("needs = \"a shell\"");
    let release = project.publish();
    for (left_out, refused) in [
        ("art/raw/one", true),
        ("art/raw", true),
        ("art", true),
        ("Art/RAW", true),
        ("art/ra", false),
        // A file or a link can't have anything in it.
        ("art/raw/one/two", true),
        ("art/link/one", true),
        ("Art/LINK/one/two", true),
        ("art/lin", false),
        ("raw", false),
    ] {
        let mut tar = tar::Builder::new(Vec::new());
        add(&mut tar, tar::EntryType::Directory, "art", "");
        add(&mut tar, tar::EntryType::Directory, "art/raw", "");
        add(&mut tar, tar::EntryType::Regular, "art/raw/one", "");
        add(&mut tar, tar::EntryType::Symlink, "art/link", "raw");
        let archive = zstd::encode_all(&tar.into_inner().unwrap()[..], 1).unwrap();
        let unpacked = zstd::decode_all(&archive[..]).unwrap().len();
        let forged = forge_with(&project, &release, &archive, unpacked, |record| {
            record["source"] = serde_json::json!({"left_out": [left_out]});
        });
        let to = project.dir.path().join("copy");
        let made = project
            .store
            .unpack_source(&project.local(), &forged, &to, &|| true);
        if refused {
            let error = made.unwrap_err();
            assert_eq!(error.kind, Kind::Refused, "{error}");
            assert!(error.message.contains("was left out"), "{error}");
            assert!(!to.exists());
        } else {
            made.unwrap();
            fs::remove_dir_all(&to).unwrap();
        }
    }
}

/// What there is to say about a release that this computer has only the source of.
#[test]
fn needing_a_build_is_a_state_that_starts_nothing() {
    let here = Target::current();
    let run = "build = [\"make\"]\nneeds = 'a \"C\" compiler'\nrun.play = [\"p\"]";
    let publish = |lines: &str| {
        let project = Project::for_others();
        let text = manifest(other_target(), &format!("[source]\n{lines}\n"));
        project.write("rampe.toml", &text);
        project.commit();
        let release = project.publish();
        (project, release)
    };
    let not_here = format!("targets = [\"{}\"]\n{run}", other_target());
    for (lines, expected, line) in [
        (
            "needs = \"a compiler\"",
            State::NotForThisPlatform,
            "doesn't say how",
        ),
        (&not_here, State::NotForThisPlatform, "can be built only on"),
        (
            run,
            State::BuildingNotAllowed,
            "\nWhat building needs, in the words of its publisher on `lab`: \"a \\\"C\\\" compiler\"",
        ),
        (
            &format!("targets = [\"{here}\"]\n{run}"),
            State::BuildingNotAllowed,
            "`rampe source set lab --build on`",
        ),
    ] {
        let (project, release) = publish(lines);
        assert_eq!(project.store.state(&release, &here), expected, "{lines}");
        let (store, source) = launcher(&project);
        sync(&project, &store);
        want_all(&store);
        let release = source.releases().unwrap().releases.remove(0);
        assert_eq!(store.state(&release, &here), expected);
        let go_on = &mut |_| std::ops::ControlFlow::Continue(());
        let refused = |result: Result<()>| {
            let error: Error = result.unwrap_err();
            assert_eq!(error.kind, Kind::Unavailable);
            for part in ["has no build for", "carries its source", line] {
                assert!(error.message.contains(part), "{part}: {error}");
            }
            assert!(!error.message.contains(".."), "{error}");
        };
        // Also with the source here.
        for _ in 0..2 {
            refused(store.download(&source, &release, &here, go_on));
            refused(store.prepare(&source, &release, &here).map(|_| ()));
            let ahead = store.look_ahead(&here, &careless(), jiff::Timestamp::now(), &|_| false);
            let ahead = ahead.unwrap();
            assert!(ahead.next.is_none() && ahead.wanted.is_empty());
            store.download_source(&source, &release, go_on).unwrap();
            assert_eq!(store.state(&release, &here), expected);
            assert!(!store.is_unpacked(&release, &here));
        }
    }
    // With a build it is as ever, and when the source is gone there is nothing to build from.
    let project = Project::new();
    project.source(run);
    let release = project.publish();
    assert_eq!(project.store.state(&release, &here), State::Ready);
    assert!(release.record().buildable(&here).is_none());
    let (project, release) = publish(run);
    assert!(release.record().buildable(&here).is_some());
    fs::remove_file(project.blob(PayloadKind::Source, &release)).unwrap();
    assert_eq!(project.store.state(&release, &here), State::Expired);
    assert!(project.store.source_is_gone(&release, &here));
    let error = project.store.prepare(&project.local(), &release, &here);
    let error = error.map(|_| ()).unwrap_err();
    assert_eq!(error.kind, Kind::Unavailable);
    assert!(error.message.ends_with("that is gone too"), "{error}");
}

/// A release can't be corrected later, so nobody signs one that can never be built.
#[test]
fn a_release_starts_building_with_what_is_in_its_source() {
    let project = Project::new();
    let program = |name: &str, mode| {
        project.write(name, "#!/bin/sh\n");
        fs::set_permissions(project.path(name), fs::Permissions::from_mode(mode)).unwrap();
    };
    program("tools/islands", 0o755);
    program("tools/plain", 0o644);
    program("ignored/made", 0o755);
    program("clock.sh", 0o755);
    project.link("bin", "tools");
    project.link("tools/other", "../bin/islands");
    project.link("tools/flat", "plain");
    project.link("top", "clock.sh");
    project.commit();
    for good in [
        r#"run.play = ["tools/islands"]"#,
        r#"run.play = ["bin/other"]"#,
        "build = [\"tools/islands\"]\nrun.play = [\"ignored/made\"]",
        "build = [\"make\"]\nrun.play = [\"out/later\"]",
        r#"run.play = ["sh", "clock.sh"]"#,
        r#"run.play = ["env", "./clock.sh"]"#,
        r#"run.play = ["tools"]"#,
    ] {
        project.source(good);
        project.plan().unwrap();
    }
    let missing = ["is no file in the source", "`git add` it"];
    let plain = ["isn't executable", "`chmod +x` it"];
    let top = ["at the top of the source", r#"["sh", "clock.sh"]"#];
    for (bad, parts) in [
        (r#"run.play = ["tools/nope"]"#, missing),
        (r#"run.play = ["ignored/made"]"#, missing),
        (r#"run.play = ["tools/islands/x"]"#, missing),
        ("build = [\"tools/nope\"]\nrun.play = [\"p\"]", missing),
        ("build = [\"ignored/made\"]\nrun.play = [\"p\"]", missing),
        (r#"run.play = ["tools/plain"]"#, plain),
        (r#"run.play = ["bin/flat"]"#, plain),
        (r#"run.play = ["clock.sh"]"#, top),
        (r#"run.play = ["top"]"#, top),
        ("build = [\"clock.sh\"]\nrun.play = [\"p\"]", top),
        ("build = [\"make\"]\nrun.play = [\"clock.sh\"]", top),
    ] {
        project.source(bad);
        println!("{bad}");
        project.refused(&parts);
        let plan = project.plan_with(|request| request.no_source = true);
        plan.unwrap();
    }
    // A directory is no program either.
    project.write("tools/dir/x", "");
    project.commit();
    project.source(r#"run.play = ["tools/dir"]"#);
    project.refused(&missing);
}

/// A project with everything that format 2 can say and with `[source]` alone. `tests/format-2` has
/// its manifest and the record, signature and key of the last Rampe from before format 3.
fn project_before_format_3() -> Project {
    let project = Project::new();
    for old in ["app", "build.sh"] {
        fs::remove_file(project.path(old)).unwrap();
    }
    project.write(".gitignore", "dist/\n");
    project.write("rampe.toml", include_str!("format-2/rampe.toml"));
    project.write("tools/islands", "#!/bin/sh\necho islands\n");
    project.write("dist/sunward", "#!/bin/sh\necho \"$@\"\n");
    for program in ["tools/islands", "dist/sunward"] {
        let executable = fs::Permissions::from_mode(0o755);
        fs::set_permissions(project.path(program), executable).unwrap();
    }
    project.write("art/caf\u{e9}.txt", "warm\n");
    project.link("latest", "art//caf\u{e9}.txt");
    project.commit();
    project
}

#[test]
fn a_release_that_needs_nothing_new_is_written_as_before() {
    const BEFORE: &str = include_str!("format-2/release.json");
    let project = project_before_format_3();
    let before: serde_json::Value = serde_json::from_str(BEFORE).unwrap();
    let text = |name: &str| before[name].as_str().unwrap().to_owned();
    let mut plan = project
        .plan_with(|r| {
            r.title = Some(text("title"));
            r.notes = text("notes");
            r.version = Some(text("version"));
            r.revision = Some(text("revision"));
        })
        .unwrap();
    assert!(!plan.commit.as_ref().unwrap().dirty);
    plan.commit = serde_json::from_value(before["commit"].clone()).unwrap();
    let release = project.try_publish(&plan).unwrap();
    let record = release.record();
    let path = format!("releases/local/sunward/{}/release.json", record.release);
    let written = fs::read_to_string(project.store.root().join(path)).unwrap();
    // Only its name and time are its own. The hashes of the payloads are in there too.
    let written = written
        .replace(record.release.as_str(), &text("release"))
        .replace(&record.created.to_string(), &text("created"));
    assert_eq!(written, BEFORE);
    assert!(BEFORE.contains("\"kind\": \"source\""));
}

#[test]
fn a_release_from_before_format_3_is_still_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    Store::open(&root).unwrap();
    let release = root.join("releases/lab/sunward/20261223-030655-09ba20");
    fs::create_dir_all(&release).unwrap();
    fs::write(
        release.join("release.json"),
        include_str!("format-2/release.json"),
    )
    .unwrap();
    let signature = include_bytes!("format-2/release.sig");
    fs::write(release.join("release.sig"), signature).unwrap();
    let key = include_str!("format-2/publish.pub").trim().parse().unwrap();
    let source = TrustedSource::new(id("lab"), vec![key], Directory::new(&root, id("lab")));
    let listing = source.releases().unwrap();
    assert!(listing.refused.is_empty(), "{:?}", listing.refused);
    assert_eq!(listing.releases[0].record().format, 2);
}

/// What is unpacked to be built is as untrusted as what somebody unpacks to look at it.
#[test]
fn source_that_breaks_the_rules_is_not_built() {
    let project = Project::for_others();
    let lines = "[source]\nbuild = [\"true\"]\nrun.play = [\"first\"]\n";
    project.write("rampe.toml", &manifest(other_target(), lines));
    project.commit();
    let release = project.publish();
    let (store, here) = (&project.store, Target::current());
    let question = store.building_question(&id(Store::LOCAL)).unwrap();
    store.allow_building(&question).unwrap();
    use tar::EntryType::{Directory, Fifo, Regular, Symlink};
    for (kind, name, link, left_out, expected) in [
        (Regular, "../evil", "", None, "allowed"),
        (Directory, ".git", "", None, "for a repository"),
        (Symlink, "l", "../evil", None, "outside"),
        (Symlink, "l", "/bin", None, "l"),
        (Fifo, "pipe", "", None, "pipe"),
        (Regular, "art/one", "", Some("art/one"), "was left out"),
        // This one is fine.
        (Regular, "art/one", "", None, ""),
    ] {
        let mut tar = tar::Builder::new(Vec::new());
        add(&mut tar, Regular, "first", "");
        if name.starts_with("art/") {
            add(&mut tar, Directory, "art", "");
        }
        add(&mut tar, kind, name, link);
        let archive = tar.into_inner().unwrap();
        let unpacked = archive.len();
        let archive = zstd::encode_all(&archive[..], 1).unwrap();
        let forged = forge_with(&project, &release, &archive, unpacked, |record| {
            if let Some(path) = left_out {
                record["source"]["left_out"] = serde_json::json!([path]);
            }
        });
        let making = store.start_making(&project.local(), &forged, &here, false, &|| true);
        if expected.is_empty() {
            assert!(making.unwrap().is_some());
            continue;
        }
        let error = making.err().expect(name);
        assert_eq!(error.kind, Kind::Refused, "{name}: {error}");
        assert!(error.message.contains(expected), "{name}: {error}");
        let made = fs::read_dir(store.root().join("made-here")).unwrap();
        assert_eq!(made.count(), 0, "{name}");
        assert!(!store.root().join("made-here/evil").exists());
    }
}
