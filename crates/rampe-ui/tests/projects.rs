//! What the window does with projects, against a repository on this computer.

mod common;
#[path = "common/projects.rs"]
mod scene;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::Desk;
use rampe_core::project::{ChangeKind, OnlyHere, Pace, Whereabouts};
use rampe_core::store::{ReleaseRef, Store};
use rampe_ui::engine::ProjectsPace;
use rampe_ui::model::{Snapshot, State};
use rampe_ui::project::{Decision, Do, Problem, Removable, Stand, Work};
use scene::{Scene, at, branch, here, library, manifest, quickly};

fn problem(data: &Snapshot, name: &str) -> Option<Problem> {
    branch(data, name)?.problem.clone()
}

/// The text of a problem that is no conflict.
fn failure(data: &Snapshot, name: &str) -> Option<(String, Option<Decision>)> {
    match problem(data, name)? {
        Problem::Failed { text, decision, .. } => Some((text, decision)),
        _ => None,
    }
}

#[test]
fn a_project_is_added_and_its_branches_are_there() {
    let scene = Scene::new();
    let mut desk = scene.desk();
    let data = desk.until("there are none", |d| {
        !d.runs.as_ref().unwrap().iter().any(|_| true)
    });
    assert!(data.projects.all.is_empty());
    let add = |dir: &str| Do::Add {
        name: common::id("game"),
        url: scene.url(),
        dir: Some(scene.path(dir)),
    };
    desk.project(add("work"));
    let data = desk.until("it is being added", |d| d.projects.adding.is_some());
    let url = scene.url();
    assert_eq!(data.projects.adding.unwrap().url, url.as_str());
    let data = desk.until("it is there", |d| branch(d, "look").is_some());
    let look = branch(&data, "look").unwrap();
    let tip = look.tip.as_ref().unwrap();
    assert_eq!((&*tip.subject, &*tip.author), ("Warmer light", "Agent"));
    // Before anything is opened, in the app's own words.
    assert_eq!(look.how, Some(Ok("Open in Godot".to_owned())));
    assert!(look.here.is_none());
    // A look that finds it a moment before leaves that to the press.
    assert_eq!(
        (data.projects.adding, data.projects.not_added),
        (None, None)
    );

    // Again under the same name.
    desk.project(add("other"));
    let data = desk.until("it is refused", |d| d.projects.not_added.is_some());
    let reason = data.projects.not_added.unwrap().reason;
    assert!(reason.contains("already"), "{reason}");
    desk.project(Do::Remove(common::id("game"), Vec::new()));
    desk.until_told("game is removed from this computer.");
    desk.until("it is gone", |d| d.projects.all.is_empty());
    assert!(!scene.path("store/projects/game").exists());
}

#[test]
fn a_repository_that_isnt_there_is_not_added_and_one_that_hangs_can_be_stopped() {
    let scene = Scene::new();
    let mut desk = scene.desk();
    let url = scene.path("nothing.git").to_str().unwrap().parse().unwrap();
    desk.project(Do::Add {
        name: common::id("nothing"),
        url,
        dir: Some(scene.path("work")),
    });
    let data = desk.until("it says why", |d| d.projects.not_added.is_some());
    assert!(data.projects.all.is_empty());

    // Somebody who takes the connection and says nothing.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    desk.project(Do::Add {
        name: common::id("silent"),
        url: format!("https://127.0.0.1:{port}/game.git")
            .parse()
            .unwrap(),
        dir: Some(scene.path("work")),
    });
    desk.until("it tries", |d| d.projects.adding.is_some());
    let begin = Instant::now();
    desk.project(Do::StopAdding);
    let data = desk.until("it stopped", |d| d.projects.adding.is_none());
    assert!(begin.elapsed() < Duration::from_secs(5));
    // Whoever stopped it needn't hear that it stopped.
    assert_eq!(
        (data.projects.all.len(), data.projects.not_added),
        (0, None)
    );
}

#[test]
fn a_branch_is_opened_changed_and_sent() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.open("look");
    // A double click is one.
    desk.open("look");
    desk.until("it is opening", |d| {
        matches!(branch(d, "look").unwrap().work, Some(Work::Opening { .. }))
    });
    let data = desk.until("it is open", |d| branch(d, "look").unwrap().is_running());
    let look = here(&data, "look").unwrap();
    let dir = |dir: &Path| fs::canonicalize(dir).unwrap();
    assert_eq!(dir(&look.tree.dir), dir(&scene.path("work/look")));
    assert_eq!(branch(&data, "look").unwrap().ended, 0);
    // The other one can be opened meanwhile.
    desk.opened("main");

    // What is saved in the editor shows up by itself, and doesn't look sent.
    scene.write("work/look/look.txt", "warmer\n");
    scene.write("work/look/new.txt", "new\n");
    let changed = |d: &Snapshot| here(d, "look").map_or(0, |h| h.tree.changed.len());
    let data = desk.until("the changes show", |d| changed(d) == 2);
    let look = here(&data, "look").unwrap();
    let kinds = look.tree.changed.iter().map(|c| (&*c.path, c.kind));
    assert_eq!(
        kinds.collect::<Vec<_>>(),
        [
            ("look.txt", ChangeKind::Changed),
            ("new.txt", ChangeKind::Added)
        ]
    );
    assert_eq!(look.waiting().unwrap(), "2 changed files");
    assert_eq!(look.sent_to(), None);

    desk.send_words("look", "Even warmer");
    let data = desk.until("it is sent", |d| {
        here(d, "look").unwrap().sent_to().is_some()
    });
    let look = here(&data, "look").unwrap();
    assert_eq!(look.sent_to(), Some("rampe/look/1"));
    assert!(look.sent.is_some());
    assert_eq!(scene.sides(), ["rampe/look/1"]);
    let args = ["log", "-1", "--format=%an: %s", "rampe/look/1"];
    assert_eq!(scene.git("game.git", &args), "Person: Even warmer");
    // The branch itself is as it was.
    assert_eq!(
        scene.git("game.git", &["log", "-1", "--format=%s", "look"]),
        "Warmer light"
    );

    // A program ends once for whoever counts, also if it was seen by both threads.
    scene.close_editor(0);
    desk.until("one of them has ended", |d| {
        d.projects.branches().any(|b| b.ended == 1)
    });
    scene.close_editor(0);
    let data = desk.until("both have ended", |d| {
        d.projects.branches().all(|b| b.ended == 1)
    });
    let problems: Vec<_> = data.projects.branches().map(|b| &b.problem).collect();
    assert_eq!(problems, [&None, &None]);
}

#[test]
fn new_commits_come_when_somebody_asks_for_them() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.write("agent/world.txt", "one\ntwo\nthree\nfour\n");
    scene.push("look", "A fourth");
    desk.project(Do::Ask(common::id("game")));
    let data = desk.until("they are known", |d| {
        here(d, "look").is_some_and(|h| !h.new.is_empty())
    });
    let look = branch(&data, "look").unwrap();
    assert!(look.has_new() && !look.is_stuck());
    let new = look.here.as_ref().unwrap();
    assert_eq!(new.new[0].subject, "A fourth");
    assert!(
        !scene.read("work/look/world.txt").contains("four"),
        "nobody asked for it"
    );
    assert_eq!(look.tip.as_ref().unwrap().subject, "A fourth");

    // Not while the editor is open, which would save the old ones over them.
    desk.project(Do::Get(at("look")));
    let data = desk.until("it is refused", |d| failure(d, "look").is_some());
    let (text, _) = failure(&data, "look").unwrap();
    assert!(text.contains("Close it first"), "{text}");
    assert!(!scene.read("work/look/world.txt").contains("four"));
    assert!(branch(&data, "look").unwrap().has_new());
    scene.close_editor(0);
    desk.until("it has ended", |d| {
        let look = branch(d, "look").unwrap();
        look.ended == 1 && look.has_new()
    });
    desk.project(Do::Get(at("look")));
    desk.until_told("The new commits are here.");
    assert!(scene.read("work/look/world.txt").contains("four"));
    desk.until("they are here", |d| !branch(d, "look").unwrap().has_new());

    // Both have changed the same line. Nothing here is touched, and the page can say it.
    scene.write("work/look/world.txt", "mine\n");
    desk.send_words("look", "Mine");
    desk.until("it is sent", |d| {
        branch(d, "look").unwrap().work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
    scene.write("agent/world.txt", "theirs\n");
    scene.push("look", "Theirs");
    desk.project(Do::Get(at("look")));
    let data = desk.until("it says so", |d| problem(d, "look").is_some());
    let files = vec!["world.txt".to_owned()];
    assert_eq!(problem(&data, "look"), Some(Problem::Conflict { files }));
    assert_eq!(scene.read("work/look/world.txt"), "mine\n");
    // The agent takes them over. Then it is no conflict any more, and nobody has to say so.
    scene.git("agent", &["fetch", "--quiet"]);
    let merge = [
        "merge",
        "--quiet",
        "-X",
        "theirs",
        "-m",
        "Take over",
        "origin/rampe/look/1",
    ];
    scene.git("agent", &merge);
    scene.git("agent", &["push", "--quiet", "origin", "look"]);
    desk.project(Do::Ask(common::id("game")));
    desk.until("it is solved", |d| {
        problem(d, "look").is_none() && branch(d, "look").unwrap().has_new()
    });
    desk.project(Do::Get(at("look")));
    desk.until("they are here", |d| !branch(d, "look").unwrap().has_new());
}

#[test]
fn somebody_can_start_again_and_remove_a_folder() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.write("work/look/look.txt", "mine\n");
    // Refused while it is open and while something isn't sent.
    desk.project(Do::Again(at("look")));
    let data = desk.until("it is refused", |d| problem(d, "look").is_some());
    let Some(Problem::Failed { heading, .. }) = problem(&data, "look") else {
        panic!("{data:#?}");
    };
    assert_eq!(heading, "It didn't start again");
    scene.close_editor(0);
    desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    // It is said before anybody is asked something, and also if nobody has looked.
    let is_refused = |d: &Snapshot| {
        let heading = "The folder is still there";
        matches!(problem(d, "look"), Some(Problem::Failed { heading: h, .. }) if h == heading)
    };
    for what in [
        Do::AskToClose(at("look")),
        Do::Close(at("look"), Vec::new()),
    ] {
        desk.project(what);
        desk.until("it begins", |d| branch(d, "look").unwrap().work.is_some());
        desk.until("it is refused", is_refused);
    }
    assert!(desk.leaving.is_empty());
    assert_eq!(scene.read("work/look/look.txt"), "mine\n");

    // Somebody rewrites the branch while there are own commits here.
    desk.send_words("look", "Mine");
    desk.until("it is sent", |d| {
        branch(d, "look").unwrap().work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
    scene.write("agent/look.txt", "rewritten\n");
    scene.git(
        "agent",
        &[
            "commit",
            "--quiet",
            "--all",
            "--amend",
            "-m",
            "In other words",
        ],
    );
    scene.git("agent", &["push", "--quiet", "--force", "origin", "look"]);
    desk.project(Do::Get(at("look")));
    let data = desk.until("it can't get them", |d| {
        let look = branch(d, "look").unwrap();
        look.is_stuck() && look.work.is_none()
    });
    assert!(branch(&data, "look").unwrap().has_new());
    desk.project(Do::Again(at("look")));
    desk.until_told(
        "“look” is here as its newest commit has it. What you had stays on rampe/look/1.",
    );
    assert_eq!(scene.read("work/look/look.txt"), "rewritten\n");
    assert_eq!(scene.sides(), ["rampe/look/1"]);

    let folder = Removable::Folder(at("look"));
    assert_eq!(desk.asked(&folder).files, []);
    desk.project(Do::Close(at("look"), Vec::new()));
    desk.until_told("The folder of “look” is removed.");
    desk.until("it is not open here", |d| here(d, "look").is_none());
    assert!(!scene.path("work/look").exists());
}

/// Git ignores them, so nobody else has them.
#[test]
fn what_was_never_sent_goes_only_if_it_was_shown() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.close_editor(0);
    desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    let one = |path: &str, size| OnlyHere {
        branch: "look".into(),
        path: path.into(),
        size,
        repository: false,
        aside: None,
    };
    fs::create_dir(scene.path("work/look/out")).unwrap();
    scene.write("work/look/out/cache.txt", "12345");
    let folder = Removable::Folder(at("look"));
    let shown = desk.asked(&folder).files;
    assert_eq!(shown, [one("out/", 5)]);
    assert!(scene.path("work/look/out/cache.txt").exists());

    // Something else came while the question was open.
    fs::create_dir(scene.path("work/look/bin")).unwrap();
    scene.write("work/look/bin/mine.txt", "mine\n");
    desk.project(Do::Close(at("look"), shown.clone()));
    let data = desk.until("it is refused", |d| failure(d, "look").is_some());
    let (text, _) = failure(&data, "look").unwrap();
    assert!(text.contains("only here: bin"), "{text}");
    assert!(!text.contains("out"), "{text}");
    // The same for the whole project.
    let game = common::id("game");
    desk.project(Do::Remove(game.clone(), shown));
    desk.until_told("only here: bin");
    assert_eq!(scene.read("work/look/bin/mine.txt"), "mine\n");
    assert_eq!(scene.read("work/look/out/cache.txt"), "12345");

    let mut shown = desk.asked(&Removable::Project(game.clone())).files;
    shown.sort();
    assert_eq!(shown, [one("bin/", 5), one("out/", 5)]);
    desk.project(Do::Remove(game, shown));
    desk.until("it is gone", |d| d.projects.all.is_empty());
    assert!(!scene.path("work/look").exists());
}

#[test]
fn files_that_were_put_aside_are_named_as_long_as_they_are_there() {
    let scene = Scene::added();
    fs::create_dir_all(scene.path("work/look (kept)")).unwrap();
    scene.write("work/look (kept)/look.txt", "mine\n");
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    let data = desk.opened("look");
    let kept = &here(&data, "look").unwrap().tree.kept;
    assert_eq!(kept.len(), 1);
    assert!(kept[0].ends_with("look (kept)/look.txt"));
    // Once is enough.
    assert_eq!(branch(&data, "look").unwrap().remarks, Vec::<String>::new());
    scene.close_editor(0);
    desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    desk.close_folder("look");
    desk.until_told("Files of yours from before are still there: ");
    assert_eq!(scene.read("work/look (kept)/look.txt"), "mine\n");
    desk.opened("look");
    scene.close_editor(0);
    fs::remove_dir_all(scene.path("work/look (kept)")).unwrap();
    desk.until("they are gone", |d| {
        here(d, "look").is_some_and(|h| h.tree.kept.is_empty())
    });
}

#[test]
fn what_fits_no_release_can_be_opened_anyway() {
    let scene = Scene::added();
    scene.write("agent/rampe.toml", &manifest(&library()));
    scene.push("look", "The library");
    scene.publish("With engine one");
    scene.write("agent/native/lib.txt", "engine two\n");
    scene.push("look", "Engine two");
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.open("look");
    let data = desk.until("it says why", |d| failure(d, "look").is_some());
    let (text, decision) = failure(&data, "look").unwrap();
    assert!(text.contains("its own bin/lib"), "{text}");
    assert!(!text.contains("--anyway"), "{text}");
    let Some(Decision::OpenAnyway(misfit)) = decision else {
        panic!("{decision:?}");
    };
    assert_eq!(misfit.made_from, ["native"]);
    let nearest = data.release(&misfit.nearest.unwrap()).unwrap();
    assert_eq!(nearest.title, "With engine one");

    desk.project(Do::Open {
        at: at("look"),
        anyway: true,
    });
    let data = desk.until("it is open", |d| {
        let look = branch(d, "look").unwrap();
        look.is_running() && look.work.is_none()
    });
    let look = branch(&data, "look").unwrap();
    assert!(
        look.remarks[0].contains("something else"),
        "{:?}",
        look.remarks
    );
    assert_eq!(look.problem, None);
    assert_eq!(scene.read("work/look/bin/lib"), "engine one\n");
    scene.close_editor(0);
    desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
}

#[test]
fn an_editor_that_fails_says_so_and_its_log_can_be_read() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "main").is_some());
    desk.opened("main");
    desk.project(Do::ShowLog(Some(at("main"))));
    let printed = |d: &Snapshot| {
        d.projects
            .log
            .as_ref()
            .is_some_and(|(_, log)| log.contains("editing"))
    };
    let data = desk.until("the log is there", printed);
    assert_eq!(data.projects.log.unwrap().0, at("main"));
    scene.close_editor(3);
    let data = desk.until("it has ended", |d| problem(d, "main").is_some());
    let heading = "It ended with error 3".to_owned();
    assert_eq!(problem(&data, "main"), Some(Problem::Ended { heading }));
    desk.project(Do::ShowLog(None));
    desk.until("nobody reads it", |d| d.projects.log.is_none());
    // The next time it is forgotten.
    let data = desk.opened("main");
    assert_eq!(problem(&data, "main"), None);
    scene.close_editor(0);
}

#[test]
fn changes_go_by_themselves_only_if_somebody_wants_that() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.write("work/look/look.txt", "mine\n");
    desk.until("the change shows", |d| {
        branch(d, "look").unwrap().is_unsent()
    });
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(scene.sides(), Vec::<String>::new(), "nobody pressed Send");

    // Also while the editor is open.
    desk.project(Do::SetAuto(common::id("game"), true));
    let data = desk.until("it went", |d| {
        here(d, "look").is_some_and(|h| h.sent_to().is_some())
    });
    assert!(data.projects.all[0].auto);
    assert_eq!(scene.sides(), ["rampe/look/1"]);

    // What can't go says why, with what somebody can decide.
    let file = fs::File::create(scene.path("work/look/big.bin")).unwrap();
    file.set_len(50_000_001).unwrap();
    let data = desk.until("it says why", |d| {
        here(d, "look").is_some_and(|h| h.not_sent.is_some())
    });
    let (why, decision) = here(&data, "look").unwrap().not_sent.clone().unwrap();
    assert!(why.contains("big.bin (50 MB)"), "{why}");
    assert!(matches!(decision, Some(Decision::SendLarge(_))));
    desk.project(Do::Send {
        at: at("look"),
        words: String::new(),
        large: true,
    });
    let data = desk.until("it went", |d| !branch(d, "look").unwrap().is_unsent());
    assert_eq!(here(&data, "look").unwrap().not_sent, None);

    // Switched off, nothing goes.
    desk.project(Do::SetAuto(common::id("game"), false));
    desk.until("it is off", |d| !d.projects.all[0].auto);
    let before = scene.git("game.git", &["rev-parse", "rampe/look/1"]);
    scene.write("work/look/look.txt", "later\n");
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(
        scene.git("game.git", &["rev-parse", "rampe/look/1"]),
        before
    );
    scene.close_editor(0);
}

#[test]
fn git_has_to_know_who_somebody_is() {
    let scene = Scene::added();
    let config = "store/projects/game/repository";
    scene.git(config, &["config", "--remove-section", "user"]);
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.close_editor(0);
    scene.write("work/look/look.txt", "mine\n");
    desk.until("the change shows", |d| {
        branch(d, "look").unwrap().is_unsent()
    });
    desk.send_words("look", "Mine");
    let data = desk.until("it says why", |d| failure(d, "look").is_some());
    let advice = rampe_ui::project::advice(&failure(&data, "look").unwrap().0);
    let words = &advice.words;
    assert!(words.starts_with("Git doesn't know who you are"), "{words}");
    assert_eq!(
        advice.commands,
        [
            "git config --global user.name \"Your Name\"",
            "git config --global user.email \"you@example.com\""
        ]
    );
    assert_eq!(scene.sides(), Vec::<String>::new());
}

#[test]
fn what_a_command_does_shows_up_too() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    let mut other = scene.desk();
    other.until("the project is read", |d| branch(d, "look").is_some());
    other.opened("look");
    desk.until("it is open", |d| branch(d, "look").unwrap().is_running());
    scene.write("work/look/look.txt", "mine\n");
    scene.close_editor(0);
    let data = desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    assert!(!branch(&data, "look").unwrap().is_running());
    other.send_words("look", "Mine");
    desk.until("it is sent", |d| {
        here(d, "look").unwrap().sent_to().is_some()
    });
    other.project(Do::Remove(common::id("game"), Vec::new()));
    desk.until("the project is gone", |d| d.projects.all.is_empty());
}

#[test]
fn a_window_that_closes_leaves_the_editor_open() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    assert!(!desk.engine.is_sending());
    let begin = Instant::now();
    desk.engine.stop_all();
    desk.engine.finish();
    assert!(begin.elapsed() < Duration::from_secs(3));
    // Nothing begins any more.
    desk.open("main");
    drop(desk);

    let mut next = scene.desk();
    let data = next.until("it is still open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running())
    });
    assert!(here(&data, "main").is_none());
    scene.write("work/look/look.txt", "mine\n");
    scene.close_editor(0);
    let data = next.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    assert!(branch(&data, "look").unwrap().is_unsent());
}

#[test]
fn a_silent_repository_doesnt_hide_what_happens_here() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    drop(desk);
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let settings = scene.path("store/projects/game/project.toml");
    let before = fs::read_to_string(&settings).unwrap();
    let url = scene.url().to_string();
    let away = format!("https://127.0.0.1:{port}/game.git");
    fs::write(&settings, before.replace(&url, &away)).unwrap();
    scene.git(
        "store/projects/game/repository",
        &["remote", "set-url", "origin", &away],
    );
    let fast = quickly();
    let mut desk = scene.desk_with(rampe_ui::engine::ProjectsPace {
        network: Pace {
            fetch: Some(Duration::from_millis(100)),
            network: Duration::from_secs(8),
            ..fast.network
        },
        ..fast
    });
    desk.until("the project is read", |d| here(d, "look").is_some());
    let begin = Instant::now();
    scene.write("work/look/look.txt", "mine\n");
    desk.until("the change shows", |d| {
        branch(d, "look").unwrap().is_unsent()
    });
    assert!(begin.elapsed() < Duration::from_secs(4));
    let data = desk.until("it says that nobody answers", |d| {
        d.projects.all[0].unasked.is_some()
    });
    assert!(branch(&data, "look").unwrap().is_unsent());
    scene.close_editor(0);
}

#[test]
fn a_store_without_projects_asks_nobody_for_a_git() {
    let scene = Scene::new();
    let shell = scene.path("noisy");
    let asked = scene.path("asked");
    common::write_program(&shell, &format!("touch '{}'\neval \"$3\"", asked.display()));
    let pace = rampe_ui::engine::Pace {
        projects: quickly(),
        ..common::patiently()
    };
    let mut desk = Desk::with_shell(scene.machine.root(), pace, shell);
    desk.until("it is read", |d| {
        !matches!(d.library, rampe_ui::model::Library::Opening)
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!asked.exists());
    assert!(!Store::exists(&scene.path("elsewhere")));
}

#[test]
fn a_project_that_cant_be_read_hides_no_other() {
    let scene = Scene::added();
    scene.write("store/projects/broken/project.toml", "url = 1");
    let mut desk = scene.desk();
    let data = desk.until("the other one is there", |d| {
        branch(d, "look").is_some() && d.projects.problem.is_some()
    });
    let problem = data.projects.problem.unwrap();
    assert!(problem.starts_with("broken: "), "{problem}");
    fs::remove_dir_all(scene.path("store/projects/broken")).unwrap();
    desk.until("it is gone", |d| d.projects.problem.is_none());
}

/// Such as after a merge that somebody else has still to make.
#[test]
fn a_new_folder_says_where_the_changes_from_before_are() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.write("work/look/look.txt", "mine\n");
    desk.until("the change shows", |d| {
        branch(d, "look").unwrap().is_unsent()
    });
    desk.send_words("look", "Mine");
    scene.close_editor(0);
    desk.until("it is sent and closed", |d| {
        let look = branch(d, "look").unwrap();
        look.ended == 1 && look.work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
    desk.close_folder("look");
    let data = desk.opened("look");
    let remarks = &branch(&data, "look").unwrap().remarks;
    assert!(remarks[0].contains("rampe/look/1"), "{remarks:?}");
    scene.close_editor(0);
}

#[test]
fn typed_words_stay_until_they_are_in_a_commit() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.write("work/look/look.txt", "mine\n");
    scene.close_editor(0);
    desk.until("it has changed", |d| {
        branch(d, "look").is_some_and(|b| b.is_unsent() && !b.is_running())
    });
    let kept = || scene.projects().draft(&common::id("game"), "look").unwrap();
    let keep = |desk: &Desk, words: &str| desk.project(Do::KeepWords(at("look"), words.into()));
    // Whoever types quickly gets what was typed last.
    for n in 0..20 {
        keep(&desk, &format!("Warmer {n}"));
    }
    desk.until("they are kept", |d| {
        here(d, "look").unwrap().draft.as_deref() == Some("Warmer 19")
    });
    drop(desk);
    let mut desk = scene.desk();
    let data = desk.until("the project is read", |d| here(d, "look").is_some());
    assert_eq!(
        here(&data, "look").unwrap().draft.as_deref(),
        Some("Warmer 19")
    );

    // Nothing is committed, because nobody has said who they are.
    scene.git(
        "store/projects/game/repository",
        &["config", "user.useConfigOnly", "true"],
    );
    scene.git(
        "store/projects/game/repository",
        &["config", "--unset", "user.email"],
    );
    desk.send_words("look", "Warmer 19");
    let data = desk.until("it is refused", |d| {
        branch(d, "look").unwrap().problem.is_some()
    });
    assert_eq!(branch(&data, "look").unwrap().said, 0);
    assert_eq!(kept().as_deref(), Some("Warmer 19"));

    // It is committed and can't go out. The words are in it all the same.
    scene.introduce();
    fs::rename(scene.path("game.git"), scene.path("away.git")).unwrap();
    desk.send_words("look", "Warmer 19");
    desk.until("it is committed", |d| {
        let look = branch(d, "look").unwrap();
        look.said == 1 && look.problem.is_some()
    });
    assert_eq!(kept(), None);

    // What somebody types while it goes is about something else.
    fs::rename(scene.path("away.git"), scene.path("game.git")).unwrap();
    scene.write("work/look/look.txt", "more\n");
    keep(&desk, "And more");
    keep(&desk, "And a lamp");
    desk.send_words("look", "And more");
    desk.until("it is sent", |d| {
        let look = branch(d, "look").unwrap();
        look.said == 2 && look.work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
    assert_eq!(kept().as_deref(), Some("And a lamp"));

    // They go with the folder, and nothing brings that back.
    desk.close_folder("look");
    assert_eq!(kept(), None);
    desk.engine
        .perform(rampe_ui::model::Intent::Project(Do::KeepWords(
            at("look"),
            "Too late".into(),
        )));
    assert_eq!(kept(), None);
}

#[test]
fn a_folder_that_somebody_works_in_is_there_from_the_first_look() {
    let scene = Scene::added();
    let mut desk = scene.desk();
    desk.until("the project is read", |d| branch(d, "look").is_some());
    desk.opened("look");
    scene.close_editor(0);
    desk.until("it has ended", |d| branch(d, "look").unwrap().ended == 1);
    drop(desk);
    let trees = scene.path("store/projects/game/trees");
    let tree = fs::read_dir(trees).unwrap().next().unwrap().unwrap();
    let lock = fs::File::options()
        .write(true)
        .open(tree.path().join("lock"));
    let lock = lock.unwrap();
    lock.lock().unwrap();
    let mut desk = scene.desk();
    let data = desk.until("the project is read", |d| branch(d, "look").is_some());
    assert!(here(&data, "look").is_some());
}

/// How a release stands, once somebody has looked.
fn stand(data: &Snapshot, release: &ReleaseRef) -> Option<Stand> {
    data.stand(release)
}

#[test]
fn a_release_opens_as_its_branch_and_the_next_one_comes_into_the_same_folder() {
    let scene = Scene::added();
    let one = scene.publish_branch("Warmer light", false);
    let mut desk = scene.desk();
    let data = desk.until("it can be opened", |d| {
        stand(d, &one).is_some_and(|s| s.commit == Whereabouts::OnBranch)
    });
    let found = stand(&data, &one).unwrap();
    assert_eq!(found.how, Some(Ok("Open in Godot".into())));
    assert_eq!((found.at, found.brings), (Some(at("look")), None));
    assert_eq!(data.release(&one).unwrap().state, State::OnlyBranch);
    let named = branch(&data, "look").unwrap().release.as_ref().unwrap();
    assert_eq!((&named.name, &*named.title), (&one, "Warmer light"));

    desk.open_release(&one, "look");
    // A double click is one.
    desk.open_release(&one, "look");
    let is_open = |d: &Snapshot| {
        let look = branch(d, "look").unwrap();
        look.is_running() && look.work.is_none()
    };
    // Whatever shows the open folder shows that it has the release, without a moment between.
    let data = desk.until("it is open", is_open);
    assert_eq!(stand(&data, &one).unwrap().brings, Some(0));
    assert_eq!(branch(&data, "look").unwrap().opened.as_ref(), Some(&one));
    // That is read by another thread, which can have been first.
    if !data.release(&one).unwrap().opened {
        desk.until("the store remembers it", |d| {
            d.release(&one).unwrap().opened
        });
    }

    // The agent goes on in the same branch while the person changes something.
    scene.write("work/look/look.txt", "warmer\n");
    scene.write("agent/world.txt", "one\ntwo\nfour\n");
    scene.push("look", "Four, not three");
    let two = scene.publish_branch("Four trees", false);
    // Nobody here knows its commit yet.
    let data = desk.until("the next one", |d| stand(d, &two).is_some());
    let found = stand(&data, &two).unwrap();
    assert_eq!(found.commit, Whereabouts::NotHere);
    assert_eq!(found.at, Some(at("look")));
    scene.close_editor(0);
    desk.until("it is closed", |d| {
        let look = branch(d, "look").unwrap();
        look.ended == 1 && look.is_unsent()
    });
    desk.send_words("look", "Warmer");
    desk.until("it is sent", |d| {
        branch(d, "look").unwrap().work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
    desk.open_release(&two, "look");
    let data = desk.until("the next one is open", is_open);
    assert_eq!(stand(&data, &two).unwrap().brings, Some(0));
    let at_it = here(&data, "look").unwrap().tree.release.as_ref();
    assert_eq!(at_it.unwrap().name, two);
    assert_eq!(scene.read("work/look/world.txt"), "one\ntwo\nfour\n");
    assert_eq!(scene.read("work/look/look.txt"), "warmer\n");
    scene.close_editor(0);
    desk.until("it is closed", |d| branch(d, "look").unwrap().ended == 2);
}

/// Git gets the commits of a branch before it says that the branch has them.
#[test]
fn while_the_repository_is_asked_no_release_is_called_left_behind() {
    let scene = Scene::added();
    let clone = "store/projects/game/repository";
    let mut desk = scene.desk_with(slowly());
    desk.until("the project is read", |d| branch(d, "look").is_some());
    let lock = || {
        let lock = fs::File::create(scene.path("store/projects/game/lock")).unwrap();
        lock.lock().unwrap();
        lock
    };
    let fetch = |what: &str| {
        let url = scene.url();
        let args = ["fetch", "--quiet", "--no-write-fetch-head", url.as_str()];
        scene.git(clone, &[&args as &[&str], &[what]].concat());
    };

    let held = lock();
    scene.write("agent/world.txt", "one\ntwo\nfour\n");
    scene.push("look", "Four, not three");
    fetch("refs/heads/look");
    let one = scene.publish_branch("One", false);
    let data = desk.until("it is there", |d| stand(d, &one).is_some());
    assert_eq!(stand(&data, &one).unwrap().commit, Whereabouts::NotHere);
    fetch("+refs/heads/look:refs/remotes/origin/look");
    drop(held);
    desk.until("it is on its branch", |d| {
        stand(d, &one).unwrap().commit == Whereabouts::OnBranch
    });

    // Now it is really left behind, and that is said once nobody is at it.
    let held = lock();
    scene.git("agent", &["reset", "--quiet", "--hard", "HEAD~1"]);
    scene.write("agent/world.txt", "another\n");
    scene.push("look", "Another");
    fetch("+refs/heads/look:refs/remotes/origin/look");
    let data = desk.until("the branch has moved", |d| {
        branch(d, "look").unwrap().tip.as_ref().unwrap().subject == "Another"
    });
    assert_eq!(stand(&data, &one).unwrap().commit, Whereabouts::OnBranch);
    drop(held);
    desk.until("it is left behind", |d| {
        stand(d, &one).unwrap().commit == Whereabouts::NotOnBranch
    });
}

#[test]
fn a_release_that_cant_come_in_says_why_and_changes_nothing() {
    let scene = Scene::added();
    let one = scene.publish_branch("One", false);
    let mut desk = scene.desk_with(slowly());
    desk.until("it can be opened", |d| stand(d, &one).is_some());
    desk.open_release(&one, "look");
    desk.until("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    scene.write("work/look/look.txt", "mine\n");
    scene.close_editor(0);
    desk.until("it is closed", |d| {
        let look = branch(d, "look").unwrap();
        look.ended == 1 && look.is_unsent()
    });
    desk.send_words("look", "Mine");
    desk.until("it is sent", |d| {
        branch(d, "look").unwrap().work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });

    // Both have changed the same place.
    scene.write("agent/look.txt", "theirs\n");
    scene.push("look", "Theirs");
    let two = scene.publish_branch("Two", false);
    desk.until("the next one", |d| stand(d, &two).is_some());
    desk.open_release(&two, "look");
    let data = desk.until("it says why", |d| problem(d, "look").is_some());
    let files = vec!["look.txt".to_owned()];
    assert_eq!(problem(&data, "look"), Some(Problem::Conflict { files }));
    let look = branch(&data, "look").unwrap();
    assert_eq!(look.problem_of.as_ref(), Some(&two));
    assert_eq!(stand(&data, &two).unwrap().brings, Some(1));
    assert_eq!(scene.read("work/look/look.txt"), "mine\n");
    let (first, second) = (data.release(&one).unwrap(), data.release(&two).unwrap());
    assert!(data.shows_problem(second, look) && !data.shows_problem(first, look));
    // Opening has brought the news from the repository, and the window learns that only now.
    let data = known(&mut desk, data, "Theirs");
    assert!(problem(&data, "look").is_some(), "nobody has solved it");

    // The branch goes on without that commit. The page says so, and it is no failure.
    scene.git("agent", &["reset", "--quiet", "--hard", "HEAD~1"]);
    scene.write("agent/look.txt", "another\n");
    scene.push("look", "Another");
    desk.open_release(&two, "look");
    let data = desk.until("it is on no branch", |d| {
        let look = branch(d, "look").unwrap();
        look.work.is_none() && stand(d, &two).unwrap().commit == Whereabouts::NotOnBranch
    });
    assert_eq!(problem(&data, "look"), None);
    assert!(!stand(&data, &two).unwrap().opens());

    // One that the repository doesn't have at all.
    scene.git("agent", &["switch", "--quiet", "-c", "away"]);
    scene.write("agent/look.txt", "away\n");
    scene.push("away", "Away");
    let gone = scene.publish_branch("Gone", false);
    scene.git("game.git", &["branch", "--quiet", "-D", "away"]);
    desk.until("one more", |d| stand(d, &gone).is_some());
    desk.open_release(&gone, "away");
    // Although nobody here has ever heard of that branch.
    let data = desk.until("it says why", |d| failure(d, "away").is_some());
    let (text, _) = failure(&data, "away").unwrap();
    assert!(text.contains("can push “away”"), "{text}");
    assert!(!scene.path("work/away").exists());
}

#[test]
fn a_release_waits_for_its_project() {
    let scene = Scene::new();
    let release = scene.publish_branch("Warmer light", false);
    let mut desk = scene.desk();
    let data = desk.until("somebody has looked", |d| {
        d.release(&release).is_some() && stand(d, &release).is_some()
    });
    let found = stand(&data, &release).unwrap();
    assert_eq!((found.commit, found.at), (Whereabouts::NoProject, None));
    desk.project(Do::Add {
        name: common::id("game"),
        url: scene.url(),
        dir: Some(scene.path("work")),
    });
    desk.until("it can be opened", |d| {
        stand(d, &release).is_some_and(|s| s.commit == Whereabouts::OnBranch)
    });
}

/// About as often as in real use. So a press is mostly done before the window looks again.
fn slowly() -> ProjectsPace {
    ProjectsPace {
        look: Duration::from_millis(1500),
        ..quickly()
    }
}

/// Waits until the window knows the last commit of the branch in the repository. Without a subject
/// until it knows that there is none.
#[track_caller]
fn known(desk: &mut Desk, data: Snapshot, subject: &str) -> Snapshot {
    let is_known = |d: &Snapshot| {
        let tip = branch(d, "look").and_then(|b| b.tip.as_ref());
        tip.map_or("", |tip| &tip.subject) == subject
    };
    match is_known(&data) {
        true => data,
        false => desk.until("the news is known", is_known),
    }
}

/// Opens a release, changes a file and sends that.
#[track_caller]
fn work_on(scene: &Scene, desk: &mut Desk, release: &ReleaseRef) {
    desk.until("it can be opened", |d| stand(d, release).is_some());
    desk.open_release(release, "look");
    desk.until("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    scene.write("work/look/mine.txt", "mine\n");
    scene.close_editor(0);
    desk.until("it is closed", |d| {
        let look = branch(d, "look").unwrap();
        look.ended == 1 && look.is_unsent()
    });
    desk.send_words("look", "Mine");
    desk.until("it is sent", |d| {
        branch(d, "look").unwrap().work.is_none() && here(d, "look").unwrap().sent_to().is_some()
    });
}

/// As many repositories merge. The commit is on no branch any more, and the folder has it.
#[test]
fn a_release_in_its_folder_opens_also_after_a_squash() {
    for is_known in [true, false] {
        let scene = Scene::added();
        let one = scene.publish_branch("One", false);
        let mut desk = scene.desk();
        work_on(&scene, &mut desk, &one);
        scene.git("agent", &["switch", "--quiet", "main"]);
        scene.git("agent", &["merge", "--quiet", "--squash", "look"]);
        scene.push("main", "One, squashed");
        scene.git("agent", &["push", "--quiet", "origin", ":look"]);
        let is_left = |d: &Snapshot| {
            stand(d, &one).is_some_and(|stand| stand.commit == Whereabouts::OnNoBranch)
        };
        if is_known {
            desk.project(Do::Ask(common::id("game")));
            let data = desk.until("nobody has it any more", is_left);
            assert!(stand(&data, &one).unwrap().opens());
            // Nobody needs the repository for what is here.
            fs::rename(scene.path("game.git"), scene.path("away.git")).unwrap();
        }
        desk.open_release(&one, "look");
        let data = desk.until("it is open", |d| {
            branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
        });
        assert_eq!(problem(&data, "look"), None);
        assert_eq!(branch(&data, "look").unwrap().opened.as_ref(), Some(&one));
        assert_eq!(scene.read("work/look/mine.txt"), "mine\n");
        scene.close_editor(0);
        desk.until("it is closed", |d| branch(d, "look").unwrap().ended == 2);
        if is_known {
            fs::rename(scene.path("away.git"), scene.path("game.git")).unwrap();
        }

        // Without the folder there is nothing to open, and that is no failure.
        let data = desk.close_folder("look");
        assert!(is_left(&data));
        let left = stand(&data, &one).unwrap();
        assert_eq!((left.opens(), left.brings), (false, None));
        desk.open_release(&one, "look");
        desk.until("somebody tries", |d| {
            branch(d, "look").is_some_and(|b| b.work.is_some())
        });
        let data = desk.until("it stays like that", |d| {
            branch(d, "look").is_none_or(|b| b.work.is_none())
        });
        assert_eq!(problem(&data, "look"), None);
        assert!(!scene.path("work/look").exists());
    }
}

/// There is no branch to start again from. The folder has to go, and then the release opens.
#[test]
fn a_release_of_a_branch_that_was_rewritten_merged_and_removed_has_a_way_on() {
    let scene = Scene::added();
    let one = scene.publish_branch("One", false);
    let mut desk = scene.desk_with(slowly());
    work_on(&scene, &mut desk, &one);
    scene.git("agent", &["reset", "--quiet", "--hard", "main"]);
    scene.write("agent/look.txt", "another\n");
    scene.push("look", "Another");
    let two = scene.publish_branch("Two", false);
    scene.git("agent", &["switch", "--quiet", "main"]);
    let merge = ["merge", "--quiet", "--no-ff", "-m", "Merge", "look"];
    scene.git("agent", &merge);
    scene.git("agent", &["push", "--quiet", "origin", "main", ":look"]);
    desk.until("the next one", |d| stand(d, &two).is_some());
    desk.open_release(&two, "look");
    let data = desk.until("it says why", |d| problem(d, "look").is_some());
    assert_eq!(problem(&data, "look"), Some(Problem::Rewritten));
    let look = branch(&data, "look").unwrap();
    assert_eq!(look.problem_of.as_ref(), Some(&two));
    assert!(look.here.as_ref().unwrap().tree.gone && !look.is_stuck());
    assert!(problem(&known(&mut desk, data, ""), "look").is_some());
    assert_eq!(scene.read("work/look/mine.txt"), "mine\n");

    let data = desk.close_folder("look");
    assert_eq!(problem(&data, "look"), None);
    desk.open_release(&two, "look");
    desk.until("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    assert_eq!(scene.read("work/look/look.txt"), "another\n");
    assert_eq!(scene.sides(), ["rampe/look/1"]);
    scene.close_editor(0);
    desk.until("it is closed", |d| {
        branch(d, "look").is_some_and(|b| !b.is_running())
    });
}
