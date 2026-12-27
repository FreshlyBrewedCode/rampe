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

use rampe_core::error::Kind;
use rampe_core::login::SearchPath;
use rampe_core::model::Id;
use rampe_core::project::{
    Address, Agreed, Got, Offered, Opening, Pace, Patience, Projects, Sending, Watched, Watcher,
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
fn an_old_version_doesnt_go_by_itself() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(scene.path("agent/a.txt"), "theirs\n").unwrap();
    scene.push("Theirs");
    let got = scene.projects.get_new(&id(), "main", patience()).unwrap();
    assert_eq!(got, Got::Moved);
    scene.projects.set_auto(&id(), true, patience()).unwrap();
    let mut watcher = Watcher::new(Pace {
        quiet: Duration::ZERO,
        ..pace(None)
    });
    // An editor that still had the file of before.
    fs::write(dir.join("a.txt"), "a\nmine\n").unwrap();
    let seen = scene.look(&mut watcher);
    let why = seen.worktrees[0].not_sent.clone().unwrap();
    assert!(
        why.contains("a.txt") && why.contains("If it is meant so"),
        "{why}"
    );
    assert_eq!(scene.sides(), 0);
    // Whoever says so sends it, and it isn't said again.
    let sent = scene
        .projects
        .send(&id(), "main", Sending::default(), patience())
        .unwrap();
    assert_eq!((sent.pushed, sent.remarks.len()), (true, 1));
    fs::write(dir.join("a.txt"), "a\nmine\nmore\n").unwrap();
    let seen = scene.look(&mut watcher);
    assert_eq!(seen.worktrees[0].not_sent, None);
    assert_eq!(seen.worktrees[0].worktree.unsent, 0);
}

#[test]
fn only_what_somebody_has_agreed_to_goes() {
    let scene = Scene::new();
    let dir = scene.make();
    fs::write(scene.path("agent/.gitignore"), "*.cache\n").unwrap();
    scene.push("Ignore some");
    scene.projects.get_new(&id(), "main", patience()).unwrap();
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
