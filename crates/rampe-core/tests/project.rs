//! What a window calls for projects, against a repository in a temporary directory.

#[path = "common/alone.rs"]
mod alone;

use std::fs;
use std::ops::ControlFlow;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use jiff::SignedDuration;
use rampe_core::error::Kind;
use rampe_core::login::SearchPath;
use rampe_core::model::{Id, Target};
use rampe_core::project::{
    Address, Agreed, Getting, Got, KEPT_FOR, Offered, Opening, Pace, Patience, Projects, Sending,
    SettingAside, Watched, Watcher,
};
use rampe_core::store::Store;

static GO_ON: AtomicBool = AtomicBool::new(false);

struct Scene {
    dir: tempfile::TempDir,
    projects: Projects,
}

fn id() -> Id {
    "game".parse().unwrap()
}

fn patience() -> Patience<'static> {
    Patience::of_a_person(&GO_ON)
}

#[track_caller]
fn git(dir: &Path, args: &[&str]) -> String {
    let who = [
        "-c",
        "user.name=Agent",
        "-c",
        "user.email=agent@example.com",
    ];
    let mut command = Command::new("git");
    let output = command
        .args(who)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {errors}");
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

/// The git of the tests, or a script that has it as `$REAL`.
fn search_path(dir: &Path, script: Option<&str>) -> SearchPath {
    let own = std::env::var_os("PATH").unwrap();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&own).collect();
    let real = dirs
        .iter()
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file())
        .unwrap();
    let write = |path: PathBuf, text: String| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    if let Some(script) = script {
        let real = real.display();
        write(
            dir.join("shim/git"),
            format!("#!/bin/sh\nREAL='{real}'\n{script}\n"),
        );
        dirs.insert(0, dir.join("shim"));
    }
    let path = std::env::join_paths(dirs).unwrap();
    let path = path.to_str().unwrap();
    let shell = write(
        dir.join("shell"),
        format!("#!/bin/sh\nPATH='{path}'; export PATH\nfor last; do :; done\neval \"$last\"\n"),
    );
    SearchPath::from_shell(&shell, &|| true)
}

impl Scene {
    fn new() -> Self {
        alone::without_own_git_settings();
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        git(
            dir.path(),
            &["init", "--quiet", "--bare", "-b", "main", "game.git"],
        );
        git(dir.path(), &["clone", "--quiet", "game.git", "agent"]);
        fs::write(path("agent/a.txt"), "a\n").unwrap();
        let store = Store::open(&path("store")).unwrap();
        let projects = Projects::new(store, search_path(dir.path(), None));
        let scene = Scene { dir, projects };
        scene.push("Begin");
        let url: Address = scene.path("game.git").to_str().unwrap().parse().unwrap();
        let place = scene.path("work");
        scene
            .projects
            .add(&url, Some(id()), Some(&place), patience())
            .unwrap();
        // This one knows the person, so that nothing depends on who runs the tests.
        let repository = scene.projects.repository(&id());
        git(&repository, &["config", "user.name", "Person"]);
        git(&repository, &["config", "user.email", "person@example.com"]);
        scene
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn push(&self, message: &str) {
        let agent = self.path("agent");
        git(&agent, &["add", "--all"]);
        git(&agent, &["commit", "--quiet", "-m", message]);
        git(&agent, &["push", "--quiet", "origin", "HEAD"]);
    }

    /// Makes the worktree. There is no program to start, so that much is an error.
    fn make(&self) -> PathBuf {
        let offered = Offered {
            tell: &|_| {},
            go_on: &|| ControlFlow::Continue(()),
        };
        let opened = self
            .projects
            .open(&id(), "main", Opening::default(), &offered, patience());
        assert!(opened.is_err());
        let dir = self.projects.status(&id(), "main", patience()).unwrap().dir;
        assert!(dir.join("a.txt").exists());
        dir
    }

    fn look(&self, watcher: &mut Watcher) -> Watched {
        let mut all = watcher.look(&self.projects, &GO_ON).unwrap();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn sides(&self) -> usize {
        let all = git(
            &self.path("game.git"),
            &["for-each-ref", "refs/heads/rampe/"],
        );
        all.lines().count()
    }
}

const QUIET: Duration = Duration::from_millis(600);

fn pace(fetch: Option<Duration>) -> Pace {
    Pace {
        quiet: QUIET,
        fetch,
        network: Duration::from_secs(20),
    }
}

#[test]
fn changes_go_by_themselves_once_it_is_quiet() {
    let scene = Scene::new();
    let dir = scene.make();
    let mut watcher = Watcher::new(pace(None));
    let write = |text: &str| fs::write(dir.join("a.txt"), text).unwrap();
    write("one\n");
    assert_eq!(
        scene.look(&mut watcher).worktrees[0].worktree.changed.len(),
        1
    );
    std::thread::sleep(QUIET * 2);
    scene.look(&mut watcher);
    assert_eq!(scene.sides(), 0, "nobody has switched it on");

    scene.projects.set_auto(&id(), true, patience()).unwrap();
    // Somebody goes on saving. That there is a pause before the last one counts for nothing.
    for text in ["two\n", "three!\n", "four!!\n"] {
        write(text);
        scene.look(&mut watcher);
        assert_eq!(scene.sides(), 0);
        std::thread::sleep(QUIET / 4);
    }
    std::thread::sleep(QUIET * 2);
    let seen = scene.look(&mut watcher);
    assert_eq!(scene.sides(), 1);
    assert_eq!(
        (
            seen.worktrees[0].worktree.changed.len(),
            seen.worktrees[0].worktree.unsent
        ),
        (0, 0)
    );
    assert_eq!(
        git(&scene.path("game.git"), &["show", "rampe/main/1:a.txt"]),
        "four!!"
    );

    // What can't be sent by itself is said, once, and not tried again every second.
    fs::File::create(dir.join("big.bin"))
        .unwrap()
        .set_len(50_000_001)
        .unwrap();
    scene.look(&mut watcher);
    std::thread::sleep(QUIET * 2);
    let seen = scene.look(&mut watcher);
    assert!(
        seen.worktrees[0]
            .not_sent
            .as_ref()
            .unwrap()
            .contains("big.bin")
    );
    fs::remove_file(dir.join("big.bin")).unwrap();
    assert_eq!(scene.look(&mut watcher).worktrees[0].not_sent, None);
}

#[test]
fn a_look_asks_the_remote_now_and_then() {
    let scene = Scene::new();
    scene.make();
    let mut watcher = Watcher::new(pace(Some(Duration::from_secs(3600))));
    assert_eq!(scene.look(&mut watcher).worktrees[0].worktree.new, 0);
    fs::write(scene.path("agent/b.txt"), "b\n").unwrap();
    scene.push("More");
    assert_eq!(scene.look(&mut watcher).worktrees[0].worktree.new, 0);
    watcher.ask_now(&id());
    assert_eq!(scene.look(&mut watcher).worktrees[0].worktree.new, 1);
    // A remote that is away takes nothing from what is known here.
    fs::rename(scene.path("game.git"), scene.path("away.git")).unwrap();
    watcher.ask_now(&id());
    let seen = scene.look(&mut watcher);
    assert!(seen.error.unwrap().contains("git could not"));
    assert_eq!(seen.worktrees.len(), 1);
}

#[test]
fn a_look_does_one_thing_over_the_network() {
    let scene = Scene::new();
    let dir = scene.make();
    let log = scene.path("log");
    let script = format!(
        "echo \" $* \" >> '{}'; exec \"$REAL\" \"$@\"",
        log.display()
    );
    let path = search_path(scene.dir.path(), Some(&script));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    projects.set_auto(&id(), true, patience()).unwrap();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    let mut watcher = Watcher::new(Pace {
        quiet: Duration::ZERO,
        ..pace(Some(Duration::ZERO))
    });
    // Both are due each time, and the remote is asked first.
    for _ in 0..3 {
        let _ = fs::remove_file(&log);
        watcher.look(&projects, &GO_ON).unwrap();
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(calls.matches(" fetch ").count(), 1, "{calls}");
        assert_eq!(calls.matches(" push ").count(), 0, "{calls}");
    }
}

#[test]
fn a_look_waits_for_nobody() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    let mut watcher = Watcher::new(pace(None));
    scene.look(&mut watcher);
    let trees = scene.path("store/projects/game/trees");
    let tree = fs::read_dir(trees).unwrap().next().unwrap().unwrap().path();
    let lock = fs::File::options()
        .write(true)
        .open(tree.join("lock"))
        .unwrap();
    lock.lock().unwrap();
    let start = Instant::now();
    let seen = scene.look(&mut watcher);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(seen.worktrees[0].busy);
    assert_eq!(seen.worktrees[0].worktree.changed.len(), 1);
    drop(lock);
    assert!(!scene.look(&mut watcher).worktrees[0].busy);
}

#[test]
fn a_remote_that_never_answers_costs_a_limited_time() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    // It doesn't even listen when it is told to stop, and neither does what it started.
    let script = "case \" $* \" in *' fetch '*|*' ls-remote '*) trap '' TERM; sleep 60 & wait; sleep 60;; esac\nexec \"$REAL\" \"$@\"";
    let path = search_path(scene.dir.path(), Some(script));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    let short = Patience {
        network: Duration::from_millis(300),
        ..patience()
    };
    let start = Instant::now();
    let error = projects.fetch(&id(), short).unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable, "{error}");
    let error = projects
        .send(&id(), "main", Sending::default(), short)
        .unwrap_err();
    assert_eq!(error.kind, Kind::Unreachable, "{error}");
    // Somebody who presses Ctrl-C doesn't wait for the limit.
    let stop = AtomicBool::new(true);
    projects
        .fetch(
            &id(),
            Patience {
                stop: &stop,
                ..patience()
            },
        )
        .unwrap_err();
    assert!(
        start.elapsed() < Duration::from_secs(30),
        "{:?}",
        start.elapsed()
    );
    // The commit is there, and goes when the network is back.
    let sent = scene
        .projects
        .send(&id(), "main", Sending::default(), patience());
    assert_eq!(sent.unwrap().files, 0);
    assert_eq!(scene.sides(), 1);
}

#[test]
fn what_gets_on_may_take_longer_than_the_limit() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    let slow = "case \" $* \" in *' push '*|*' fetch '*) for i in 1 2 3 4 5 6 7 8; do \
                printf 'Receiving objects:  %d0%% (%d/8)\\r' $i $i >&2; sleep 0.2; done;; esac\n\
                exec \"$REAL\" \"$@\"";
    let path = search_path(scene.dir.path(), Some(slow));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    let told = std::sync::Mutex::new(Vec::new());
    let tell = |line: &str| told.lock().unwrap().push(line.to_owned());
    let short = Patience {
        network: Duration::from_millis(900),
        ..patience()
    };
    let start = Instant::now();
    let url: Address = scene.path("game.git").to_str().unwrap().parse().unwrap();
    let place = scene.path("other");
    let name = Some("other".parse().unwrap());
    let added = projects.add(&url, name, Some(&place), short.telling(&tell));
    assert_eq!(added.unwrap().name.as_str(), "other");
    assert!(start.elapsed() > Duration::from_millis(1500));
    let told = told.lock().unwrap().clone();
    assert!(
        told.contains(&"Receiving objects:  30% (3/8)".to_owned()),
        "{told:?}"
    );
    // Sending by itself too.
    projects.set_auto(&id(), true, patience()).unwrap();
    let mut watcher = Watcher::new(Pace {
        quiet: Duration::ZERO,
        fetch: None,
        network: Duration::from_millis(900),
    });
    watcher.look(&projects, &GO_ON).unwrap();
    assert_eq!(scene.sides(), 1);
}

#[test]
fn a_git_that_doesnt_work_is_tried_once_in_a_while() {
    let scene = Scene::new();
    scene.make();
    // What a Mac has without Apple's tools. Each start opens a window.
    let count = scene.path("count");
    let stub = format!(
        "echo >> '{}'; echo 'xcode-select: note: No developer tools were found' >&2; exit 1",
        count.display()
    );
    let path = search_path(scene.dir.path(), Some(&stub));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    let mut watcher = Watcher::new(pace(Some(Duration::ZERO)));
    for _ in 0..5 {
        let seen = watcher.look(&projects, &GO_ON).unwrap();
        let error = seen[0].error.clone().unwrap();
        assert!(error.contains("`xcode-select --install`"), "{error}");
    }
    assert_eq!(fs::read_to_string(count).unwrap().len(), 1);
}

#[test]
fn a_slow_look_makes_the_next_one_fast() {
    let scene = Scene::new();
    scene.make();
    let log = scene.path("log");
    let slow = format!(
        "case \" $* \" in *' status '*) echo \"$GIT_OPTIONAL_LOCKS\" >> '{}'; sleep 0.5;; esac\n\
         exec \"$REAL\" \"$@\"",
        log.display()
    );
    let path = search_path(scene.dir.path(), Some(&slow));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    let mut watcher = Watcher::new(pace(None));
    for _ in 0..3 {
        watcher.look(&projects, &GO_ON).unwrap();
    }
    // Once, and not at every look if that doesn't help.
    assert_eq!(fs::read_to_string(log).unwrap(), "0\n1\n0\n0\n");
}

#[test]
fn a_look_leaves_out_what_cant_be_read() {
    let scene = Scene::new();
    scene.make();
    let broken = scene.path("store/projects/broken");
    fs::create_dir(&broken).unwrap();
    fs::write(broken.join("project.toml"), "url = 1").unwrap();
    assert_eq!(scene.look(&mut Watcher::new(pace(None))).worktrees.len(), 1);
    let unreadable = scene.projects.unreadable().unwrap();
    assert_eq!(unreadable[0].0.as_str(), "broken");
}

#[test]
fn a_file_without_the_last_changes_goes_by_itself_too() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(scene.path("agent/a.txt"), "theirs\n").unwrap();
    scene.push("Theirs");
    let got = scene
        .projects
        .get_new(&id(), "main", Getting::default(), patience())
        .unwrap()
        .got;
    assert_eq!(got, Got::Moved);
    scene.projects.set_auto(&id(), true, patience()).unwrap();
    let mut watcher = Watcher::new(Pace {
        quiet: Duration::ZERO,
        ..pace(None)
    });
    // Only the person knows whether that is meant so.
    fs::write(dir.join("a.txt"), "a\nmine\n").unwrap();
    let seen = scene.look(&mut watcher);
    assert_eq!(seen.worktrees[0].not_sent, None);
    assert_eq!(seen.worktrees[0].worktree.unsent, 0);
    assert_eq!(scene.sides(), 1);
}

#[test]
fn only_what_somebody_has_agreed_to_goes() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(scene.path("agent/.gitignore"), "*.cache\n").unwrap();
    scene.push("Ignore some");
    scene
        .projects
        .get_new(&id(), "main", Getting::default(), patience())
        .unwrap();
    let before = |branch| scene.projects.before_closing(&id(), branch, patience());
    assert_eq!(before(Some("main")).unwrap(), []);
    fs::write(dir.join("one.cache"), "1").unwrap();
    let shown = before(None).unwrap();
    assert_eq!(shown, before(Some("main")).unwrap());
    assert_eq!(
        (shown.len(), shown[0].path.as_str(), shown[0].size),
        (1, "one.cache", 1)
    );
    let close = |agreed| scene.projects.close(&id(), "main", agreed, patience());
    // Something new that they weren't shown.
    fs::write(dir.join("two.cache"), "2").unwrap();
    let error = close(Agreed::To(&shown)).unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    assert!(error.message.contains("two.cache"), "{error}");
    assert!(!error.message.contains("one.cache"), "{error}");
    let error = scene.projects.remove(&id(), Agreed::To(&shown), patience());
    assert!(error.unwrap_err().message.contains("two.cache"));
    fs::remove_file(dir.join("two.cache")).unwrap();
    assert_eq!(close(Agreed::To(&shown)).unwrap().ignored, ["one.cache"]);
    assert!(!dir.exists());
    scene
        .projects
        .remove(&id(), Agreed::To(&[]), patience())
        .unwrap();
}

/// A manifest that says how to open its branch on `target`.
fn manifest(target: &str, more: &str) -> String {
    format!(
        "[app]\nid = \"game\"\nname = \"Game\"\n[build.{target}]\noutput = \"out\"\n\
         [[action]]\nid = \"play\"\nlabel = \"Play\"\nrun.{target}.command = [\"app\"]\n{more}"
    )
}

fn checkout(target: &str) -> String {
    format!("[checkout]\nlabel = \"Open in Godot\"\nopen.{target}.command = [\"tools/edit\"]\n")
}

#[test]
fn a_commit_says_how_it_is_opened() {
    let scene = Scene::new();
    let here = Target::current();
    let here = here.as_str();
    let foreign = match here {
        "macos-arm64" => "linux-x86_64",
        _ => "macos-arm64",
    };
    let mut commits = Vec::new();
    for text in [
        manifest(here, &checkout(here)),
        manifest(here, ""),
        manifest(foreign, &checkout(foreign)),
        "[app\n".to_owned(),
        "#".repeat(1024 * 1024 + 1),
    ] {
        fs::write(scene.path("agent/rampe.toml"), text).unwrap();
        scene.push("Another manifest");
        commits.push(git(&scene.path("agent"), &["rev-parse", "HEAD"]));
    }
    commits.push(git(&scene.path("agent"), &["rev-parse", "HEAD~5"]));
    scene.projects.fetch(&id(), patience()).unwrap();
    let unknown = "0a".repeat(20);
    let mut asked: Vec<&str> = commits.iter().map(String::as_str).collect();
    asked.extend([unknown.as_str(), "--all", "HEAD\nHEAD"]);
    let how = scene
        .projects
        .how_to_open(&id(), &asked, patience())
        .unwrap();
    assert_eq!(how.len(), commits.len(), "nothing about what isn't here");
    assert_eq!(how[&commits[0]], Ok("Open in Godot".to_owned()));
    let whys = [
        "has no [checkout]",
        &format!("has no [checkout.open.{here}]"),
        "can't be read",
        "far too long",
        "has no rampe.toml at its top",
    ];
    for (commit, why) in commits[1..].iter().zip(whys) {
        let said = how[commit].as_ref().unwrap_err();
        assert!(said.contains(why), "{why}: {said}");
    }
    let nothing = scene.projects.how_to_open(&id(), &[], patience());
    assert!(nothing.unwrap().is_empty());

    // In a worktree it is what the files say now, whatever is in the commit.
    let dir = scene.make();
    let how = || {
        let tree = scene.projects.status(&id(), "main", patience()).unwrap();
        scene.projects.how_to_open_tree(&tree)
    };
    assert!(how().unwrap_err().contains("larger than"));
    fs::write(dir.join("rampe.toml"), manifest(here, &checkout(here))).unwrap();
    assert_eq!(how(), Ok("Open in Godot".to_owned()));
    fs::remove_file(dir.join("rampe.toml")).unwrap();
    assert!(how().unwrap_err().contains("has no rampe.toml"));
}

#[test]
fn a_page_can_say_what_is_new_and_when_something_went_out() {
    let scene = Scene::new();
    let dir = scene.make();
    let status = || scene.projects.status(&id(), "main", patience()).unwrap();
    let new = || {
        let new = scene.projects.new_commits(&status(), 2, patience());
        let subjects = new.unwrap().into_iter().map(|c| (c.author, c.subject));
        subjects.collect::<Vec<_>>()
    };
    let sent_at = || scene.projects.sent_at(&status());
    assert_eq!((sent_at(), new()), (None, Vec::new()));
    fs::write(dir.join("mine.txt"), "mine\n").unwrap();
    let send = || {
        let sent = scene
            .projects
            .send(&id(), "main", Sending::default(), patience());
        sent.unwrap()
    };
    assert!(send().pushed);
    let last = sent_at().unwrap();
    // Nothing more goes out, so that stays the last time.
    assert!(!send().pushed);
    assert_eq!(sent_at(), Some(last));

    // The person's own commits are not among the new ones.
    let subjects = ["One", "Two | with a bar", "Three"];
    for subject in subjects {
        fs::write(scene.path("agent/b.txt"), subject).unwrap();
        scene.push(subject);
    }
    assert_eq!(new(), [], "nobody has asked the remote");
    scene.projects.fetch(&id(), patience()).unwrap();
    assert!(scene.projects.fetched(&id()).is_some());
    let agent = |subject: &str| ("Agent".to_owned(), subject.to_owned());
    assert_eq!(new(), [agent("Three"), agent("Two | with a bar")]);
    assert_eq!(status().new, 3);
    let get = || {
        scene
            .projects
            .get_new(&id(), "main", Getting::default(), patience())
            .unwrap()
            .got
    };
    assert_eq!(get(), Got::Merged);
    assert_eq!(new(), []);
}

#[test]
fn words_are_kept_beside_the_folder_and_go_with_it() {
    let scene = Scene::new();
    let projects = &scene.projects;
    // Without a folder there is nothing that they could be about.
    projects.keep_draft(&id(), "main", "Early").unwrap();
    assert_eq!(projects.draft(&id(), "main").unwrap(), None);
    scene.make();
    let words = "Warmer,\n\nand a lämp ";
    projects.keep_draft(&id(), "main", words).unwrap();
    assert_eq!(
        projects.draft(&id(), "main").unwrap().as_deref(),
        Some(words)
    );
    // They are no change of the person's.
    let status = projects.status(&id(), "main", patience()).unwrap();
    assert!(status.changed.is_empty());
    let long = "x".repeat(300 * 1024);
    let error = projects.keep_draft(&id(), "main", &long).unwrap_err();
    assert_eq!(error.kind, Kind::Invalid);
    assert_eq!(
        projects.draft(&id(), "main").unwrap().as_deref(),
        Some(words)
    );
    projects.keep_draft(&id(), "main", " \n").unwrap();
    assert_eq!(projects.draft(&id(), "main").unwrap(), None);
    projects.keep_draft(&id(), "main", words).unwrap();
    projects
        .close(&id(), "main", Agreed::To(&[]), patience())
        .unwrap();
    assert_eq!(projects.draft(&id(), "main").unwrap(), None);
}

/// The window looks each second and a half, so nothing is asked twice.
#[test]
fn a_look_knows_what_is_set_aside_without_asking_again() {
    let scene = Scene::new();
    let dir = scene.make();
    let log = scene.path("log");
    let script = format!(
        "echo \" $* \" >> '{}'; exec \"$REAL\" \"$@\"",
        log.display()
    );
    let path = search_path(scene.dir.path(), Some(&script));
    let projects = Projects::new(Store::open(&scene.path("store")).unwrap(), path);
    let mut watcher = Watcher::new(pace(None));
    let mut look = || {
        let _ = fs::remove_file(&log);
        let seen = watcher.look(&projects, &GO_ON).unwrap().remove(0);
        let calls = fs::read_to_string(&log).unwrap().lines().count();
        (seen.worktrees[0].worktree.clone(), calls)
    };
    look();
    let (tree, before) = look();
    assert_eq!(tree.aside, []);
    let set_aside = |text: &str, setting: SettingAside<'_>| {
        fs::write(dir.join("a.txt"), text).unwrap();
        let aside = projects.set_aside(&id(), "main", setting, patience());
        aside.unwrap().unwrap()
    };
    let words = Some("For later");
    let one = set_aside(
        "one\n",
        SettingAside {
            words,
            ..SettingAside::default()
        },
    );
    let two = set_aside(
        "two\n",
        SettingAside {
            discard: true,
            ..SettingAside::default()
        },
    );
    assert_eq!((&one.words, one.until()), (&Some("For later".into()), None));
    let until = two.discarded.unwrap() + SignedDuration::try_from(KEPT_FOR).unwrap();
    assert_eq!(two.until(), Some(until));
    let all = [two.clone(), one.clone()];
    assert_eq!(look().0.aside, all);
    let (tree, after) = look();
    assert_eq!((&tree.aside[..], after), (&all[..], before));
    assert_eq!(projects.asides(&id(), patience()).unwrap(), all);
    assert_eq!(
        projects.status(&id(), "main", patience()).unwrap().aside,
        all
    );

    // Two weeks later nobody has to work on the folder for it to go.
    let clone = scene.path("store/projects/game/repository");
    let message = git(&clone, &["log", "-1", "--format=%B", &two.commit]);
    let then = two.discarded.unwrap() - SignedDuration::from_hours(15 * 24);
    let message = message.replace(&two.discarded.unwrap().to_string(), &then.to_string());
    let files = format!("{}^{{tree}}", two.commit);
    let args = ["commit-tree", "-p", &two.base, "-m", &message, &files];
    let old = git(&clone, &args);
    let name = format!("refs/rampe/aside/{}", two.id);
    git(&clone, &["update-ref", &name, &old]);
    // What isn't from Rampe is no trouble either.
    git(&clone, &["update-ref", "refs/rampe/aside/other", &two.base]);
    // Unless its clock is wrong. So it takes a second look, a day later.
    let looks = scene.path("store/projects/game/aside-old.json");
    assert_eq!(look().0.aside.len(), 2);
    let first = fs::read_to_string(&looks).unwrap();
    assert_eq!(look().0.aside.len(), 2);
    assert_eq!(fs::read_to_string(&looks).unwrap(), first);
    let then = jiff::Timestamp::now() - SignedDuration::from_hours(25);
    fs::write(&looks, format!("{{\"{}\": \"{then}\"}}", two.id)).unwrap();
    assert_eq!(look().0.aside, [one]);
    assert!(!looks.exists());
    let left = ["for-each-ref", "--format=%(refname)", &name];
    assert_eq!(git(&clone, &left), "");
}

/// Whoever says yes to something says it to that, and not to what comes later.
#[test]
fn only_the_aside_that_somebody_has_seen_goes() {
    let scene = Scene::new();
    let dir = scene.make();
    let projects = &scene.projects;
    let set_aside = |text: &str| {
        fs::write(dir.join("a.txt"), text).unwrap();
        let setting = SettingAside::default();
        let aside = projects.set_aside(&id(), "main", setting, patience());
        aside.unwrap().unwrap()
    };
    let one = set_aside("one\n");
    let seen = projects.before_closing(&id(), Some("main"), patience());
    let seen = seen.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!((&seen[0].aside, &*seen[0].path), (&Some(one.id), "a.txt"));
    set_aside("two\n");
    let agreed = Agreed::To(&seen);
    for error in [
        projects
            .close(&id(), "main", agreed, patience())
            .unwrap_err(),
        projects.remove(&id(), agreed, patience()).unwrap_err(),
    ] {
        assert_eq!(error.kind, Kind::Busy);
        assert!(error.message.contains("nobody has agreed to"), "{error}");
    }
    assert!(dir.join("a.txt").exists());
    let seen = projects.before_closing(&id(), None, patience()).unwrap();
    let closed = projects.close(&id(), "main", Agreed::To(&seen), patience());
    assert_eq!(closed.unwrap().aside.len(), 2);
}

/// Everything goes only if somebody names nothing or the folder itself.
#[test]
fn an_empty_name_does_not_mean_everything() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    let set_aside = |paths: &[PathBuf], discard: bool| {
        let setting = SettingAside {
            paths: Some(paths),
            discard,
            ..SettingAside::default()
        };
        scene.projects.set_aside(&id(), "main", setting, patience())
    };
    for discard in [false, true] {
        for paths in [&[""][..], &["a.txt", ""]] {
            let paths: Vec<_> = paths.iter().map(PathBuf::from).collect();
            let refused = set_aside(&paths, discard).unwrap_err();
            assert_eq!(refused.kind, Kind::Invalid, "{refused}");
            assert!(refused.message.contains("is empty"), "{refused}");
        }
        assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "mine\n");
    }
    let aside = set_aside(std::slice::from_ref(&dir), false)
        .unwrap()
        .unwrap();
    assert_eq!(aside.files.len(), 1);
}

/// Somebody who wants to be rid of a folder is asked once, about everything in it.
#[test]
fn what_goes_with_a_folder_is_known_before_its_changes_are_discarded() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(scene.path("agent/.gitignore"), "*.cache\n").unwrap();
    scene.push("Ignore some");
    let projects = &scene.projects;
    let get = projects.get_new(&id(), "main", Getting::default(), patience());
    get.unwrap();
    fs::write(dir.join("one.cache"), "1").unwrap();
    fs::write(dir.join("a.txt"), "mine\n").unwrap();
    assert!(
        projects
            .before_closing(&id(), Some("main"), patience())
            .is_err()
    );
    let look = || projects.before_discarding_and_closing(&id(), "main", patience());
    let seen = look().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "one.cache");
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "mine\n");
    let close = || projects.close(&id(), "main", Agreed::To(&seen), patience());
    assert_eq!(
        close().unwrap_err().kind,
        Kind::Busy,
        "they are still there"
    );
    let setting = SettingAside {
        discard: true,
        ..SettingAside::default()
    };
    let aside = projects.set_aside(&id(), "main", setting, patience());
    assert_eq!(close().unwrap().ignored, ["one.cache"]);
    // What was discarded outlives the folder.
    let left = projects.asides(&id(), patience()).unwrap();
    assert_eq!(left, [aside.unwrap().unwrap()]);
    scene.make();
    projects
        .bring_back(&id(), "main", Some(&left[0].id), patience())
        .unwrap();
    assert_eq!(fs::read_to_string(dir.join("a.txt")).unwrap(), "mine\n");

    // A commit that was never sent is another matter: nothing here would keep it.
    git(&dir, &["commit", "--quiet", "--all", "-m", "Mine"]);
    let error = look().unwrap_err();
    assert_eq!(error.kind, Kind::Busy);
    assert!(
        error.message.contains("a commit in it was never sent"),
        "{error}"
    );
}
