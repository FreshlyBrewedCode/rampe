//! Branches of a repository on this computer: adding it, opening, sending, and what comes back.

use std::fs;

use rampe_core::project::{Change, ChangeKind};
use rampe_core::{Misfit, NoFit};
use rampe_ui::project::{Branch, Decision, Do, Here, Leaving, NotAdded, Problem, Removable};
use rampe_ui::view::Pick;

use super::scene::{Scene, at, branch, here};
use super::*;

/// The projects page in front of a repository with the branches `main` and `look`.
pub(super) struct Yard<'a> {
    pub screen: Screen<'a>,
    pub desk: Desk,
    pub data: Snapshot,
    pub scene: Scene,
}

impl<'a> Yard<'a> {
    pub fn open(cx: &'a mut TestAppContext, scene: Scene) -> Self {
        let mut desk = scene.desk();
        let added = scene.path("store/projects/game").exists();
        let data = desk.until("the first look", |d| !added || branch(d, "look").is_some());
        let mut screen = Screen::open(cx);
        screen.with(|window, _| window.activate_window());
        screen.show(&data);
        screen.with(|window, cx| window.press(&shortcut("2"), cx));
        assert_eq!(screen.section(), Section::Projects);
        Yard {
            screen,
            desk,
            data,
            scene,
        }
    }

    /// With the page of `look`.
    fn at_look(cx: &'a mut TestAppContext) -> Self {
        let mut yard = Self::open(cx, Scene::added());
        yard.screen.click("others-game");
        yard.screen.click("branch-game/look");
        yard
    }

    /// The same, open here, and with something changed. The editor is closed again.
    fn changed(cx: &'a mut TestAppContext) -> Self {
        let mut yard = Self::at_look(cx);
        yard.desk.opened("look");
        yard.scene.write("work/look/look.txt", "warmer\n");
        yard.scene.close_editor(0);
        yard.wait("the change", |d| {
            branch(d, "look").is_some_and(|b| b.is_unsent() && !b.is_running())
        });
        yard
    }

    #[track_caller]
    pub fn wait(&mut self, what: &str, fits: impl Fn(&Snapshot) -> bool) {
        // It may have come with what somebody else waited for.
        if !fits(&self.data) {
            self.data = self.desk.until(what, fits);
        }
        self.screen.show(&self.data);
    }

    /// Lets the engine do what was asked for.
    pub fn pass_on(&mut self) -> Vec<Do> {
        let all = self.screen.asked.take();
        for intent in all.clone() {
            self.desk.engine.send(intent);
        }
        done(all)
    }

    /// Waits for what the engine wants a decision about, and shows it.
    #[track_caller]
    fn question(&mut self) -> Leaving {
        for _ in 0..3000 {
            if let Some(leaving) = self.desk.leaving.pop() {
                self.ask(&leaving);
                return leaving;
            }
            self.desk.listen();
        }
        panic!("never: {:?}", self.desk.told);
    }

    pub fn ask(&mut self, leaving: &Leaving) {
        let launcher = self.screen.launcher.clone();
        self.screen.with(|window, cx| {
            launcher.update(cx, |view, cx| {
                view.ask_to_remove(leaving.clone(), window, cx);
            });
        });
    }

    pub fn asked(&mut self) -> Vec<Do> {
        done(self.screen.asked.take())
    }

    /// Shows what would be if `look` were different.
    fn pretend(&mut self, change: impl FnOnce(&mut Branch)) {
        change(look(&mut self.data));
        self.screen.show(&self.data);
    }

    pub fn picked(&mut self) -> Option<Pick> {
        let launcher = self.screen.launcher.clone();
        launcher.read_with(self.screen.cx, |view, _| view.selected_branch().cloned())
    }
}

/// What was asked for about projects, without looking at logs and keeping what is typed.
fn done(asked: Vec<Intent>) -> Vec<Do> {
    let what = asked.into_iter().filter_map(|intent| match intent {
        Intent::Project(Do::ShowLog(_) | Do::KeepWords(..)) => None,
        Intent::Project(what) => Some(what),
        _ => None,
    });
    what.collect()
}

fn look(data: &mut Snapshot) -> &mut Branch {
    let mut branches = data.projects.all[0].branches.iter_mut();
    branches.find(|b| b.at == at("look")).unwrap()
}

fn tree(branch: &mut Branch) -> &mut Here {
    branch.here.as_mut().unwrap()
}

fn pick(branch: &str) -> Option<Pick> {
    Some(Pick::Branch(at(branch)))
}

fn send(words: &str) -> Do {
    Do::Send {
        at: at("look"),
        words: words.into(),
        large: false,
    }
}

#[gpui_kit::test]
fn a_project_is_added_after_a_question(cx: &mut TestAppContext) {
    let mut yard = Yard::open(cx, Scene::new());
    let url = yard.scene.url();
    let screen = &mut yard.screen;
    assert!(screen.disabled("add-project"));
    screen.click("address");
    screen.type_text(url.as_str());
    screen.click("add-project");
    // All that core says about it, word for word.
    let plain = |text: &str| {
        let words = text.split_whitespace().collect::<String>();
        words.replace(['`', '“', '”'], "")
    };
    let said = screen.label("question");
    let question = rampe_core::project::Projects::question(&url);
    assert_eq!(plain(&said), plain(&question));
    // Whoever only gets rid of it has agreed to nothing.
    for key in ["enter", "escape", &shortcut("enter"), "space"] {
        if !screen.has("question") {
            screen.click("add-project");
        }
        screen.with(|window, cx| window.press(key, cx));
        assert_eq!(screen.asked(), [], "{key}");
    }
    if !screen.has("question") {
        screen.click("add-project");
    }
    screen.click("cancel");
    assert_eq!(screen.asked(), []);

    screen.click("add-project");
    screen.click("add");
    let add = |dir| Do::Add {
        name: id("game"),
        url: url.clone(),
        dir,
    };
    assert_eq!(yard.asked(), [add(None)]);
    // The usual place is in the home of whoever runs this test.
    let work = yard.scene.path("work");
    yard.desk.project(add(Some(work)));
    yard.wait("it is being added", |d| d.projects.adding.is_some());
    assert!(yard.screen.label("adding").starts_with("Getting game."));
    assert!(!yard.screen.has("address"));
    yard.screen.click("stop-adding");
    assert_eq!(yard.asked(), [Do::StopAdding]);
    yard.wait("it is there", |d| branch(d, "look").is_some());
    // Whoever has added it sees it.
    assert_eq!(yard.picked(), Some(Pick::Project(id("game"))));
    assert_eq!(yard.screen.label("others-game"), "2 other branches");
}

#[gpui_kit::test]
fn an_address_that_is_none_is_refused_without_a_question(cx: &mut TestAppContext) {
    let mut yard = Yard::open(cx, Scene::new());
    for typed in [
        "--upload-pack=touch /tmp/x",
        "ext::sh -c whoami",
        "https://me:secret@example.com/game.git",
        "game.git",
    ] {
        let screen = &mut yard.screen;
        screen.click("address");
        screen.with(|window, cx| window.press(&shortcut("a"), cx));
        screen.type_text(typed);
        screen.with(|window, cx| window.press("enter", cx));
        assert!(!screen.has("question"), "{typed}");
        let why = screen.label("trouble");
        assert!(!why.is_empty() && !why.contains("secret"), "{typed}: {why}");
        assert_eq!(screen.asked(), []);
    }
    // What the repository says is about the address in the field, and goes with it.
    let screen = &mut yard.screen;
    screen.with(|window, cx| window.press(&shortcut("a"), cx));
    screen.type_text("https://example.com/game.git");
    assert!(!screen.has("trouble"));
    yard.data.projects.not_added = Some(NotAdded {
        url: "https://example.com/game.git".into(),
        reason: "Nobody is there.".into(),
    });
    screen.show(&yard.data);
    assert_eq!(screen.label("trouble"), "Nobody is there.");
    assert_eq!(screen.notices(), 0);
    screen.type_text("x");
    assert!(!screen.has("trouble"));
}

#[gpui_kit::test]
fn a_computer_without_releases_can_have_a_project(cx: &mut TestAppContext) {
    let mut screen = Screen::open(cx);
    screen.show(&Snapshot {
        library: Library::Missing("/nowhere".into()),
        ..Snapshot::default()
    });
    assert!(!screen.has("address"));
    screen.with(|window, cx| window.press(&shortcut("2"), cx));
    screen.click("address");
    screen.type_text("https://example.com/game.git");
    assert!(!screen.disabled("add-project"));
}

/// The whole way: open, change, close, say what it is about, send, give the name away, and get
/// what the agent made of it.
#[gpui_kit::test]
fn a_branch_goes_out_and_comes_back(cx: &mut TestAppContext) {
    let mut yard = Yard::at_look(cx);
    assert_eq!(yard.screen.label("title"), "look");
    assert_eq!(yard.screen.label("open-branch"), "Open in Godot");
    yard.screen.click("open-branch");
    let anyway = false;
    let open = |branch| Do::Open {
        at: at(branch),
        anyway,
    };
    assert_eq!(yard.pass_on(), [open("look")]);
    yard.wait("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    assert!(yard.screen.disabled("open-branch"));
    assert!(yard.screen.label("branch-game/look").contains("open now"));
    // Another one can be open too.
    yard.screen.click("branch-game/main");
    yard.screen.click("open-branch");
    assert_eq!(yard.asked(), [open("main")]);

    // They are elsewhere in the window when the editor ends.
    yard.scene.write("work/look/look.txt", "warmer\n");
    yard.wait("the change", |d| branch(d, "look").unwrap().is_unsent());
    let row = yard.screen.label("branch-game/look");
    assert!(row.contains("changes not sent"), "{row}");
    yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));
    yard.screen.rest();
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 1);
    assert_eq!(yard.screen.section(), Section::Projects);
    assert_eq!(yard.picked(), pick("look"));
    assert_eq!(
        yard.screen.label(("changed-file", 0usize)),
        "look.txt changed"
    );

    // The cursor is in the field already.
    yard.screen.type_text("Even warmer");
    assert_eq!(yard.asked(), []);
    let send_it = shortcut("enter");
    yard.screen.with(|window, cx| window.press(&send_it, cx));
    assert_eq!(yard.pass_on(), [send("Even warmer")]);
    let sent = |d: &Snapshot| here(d, "look").is_some_and(|h| h.sent_to().is_some());
    yard.wait("it is sent", sent);
    assert_eq!(yard.screen.label("copy-side-text"), "rampe/look/1");
    assert!(!yard.screen.has("words-area") && !yard.screen.has("send-changes"));
    let subject = ["log", "-1", "--format=%s", "rampe/look/1"];
    assert_eq!(yard.scene.git("game.git", &subject), "Even warmer");

    // The agent goes on.
    yard.scene.write("agent/world.txt", "one\ntwo\nfour\n");
    yard.scene.push("look", "Four, not three");
    yard.screen.with(|w, cx| w.click("project-game", cx));
    yard.screen.click("ask-now");
    assert_eq!(yard.pass_on(), [Do::Ask(id("game"))]);
    let has_new = |d: &Snapshot| branch(d, "look").is_some_and(|b| b.has_new());
    yard.wait("a new commit", has_new);
    yard.screen.click("branch-game/look");
    yard.screen.click("get-new");
    assert_eq!(yard.pass_on(), [Do::Get(at("look"))]);
    yard.wait("it is here", |d| {
        !has_new(d) && branch(d, "look").unwrap().work.is_none()
    });
    assert_eq!(yard.scene.read("work/look/world.txt"), "one\ntwo\nfour\n");
    assert_eq!(yard.scene.read("work/look/look.txt"), "warmer\n");
    assert!(!yard.screen.has("get-new"));
}

#[gpui_kit::test]
fn what_an_editor_leaves_takes_nobody_away_from_typing(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    // A branch that changed while its editor was open somewhere else.
    yard.pretend(|b| tree(b).tree.running = true);
    let screen = &mut yard.screen;
    screen.with(|window, cx| window.press(&shortcut("1"), cx));
    screen.with(|window, cx| window.press(&shortcut("f"), cx));
    screen.type_text("moss");
    yard.pretend(|b| {
        tree(b).tree.running = false;
        b.ended += 1;
    });
    assert_eq!(yard.screen.section(), Section::Releases);
    let chip = yard.screen.label("later-branch");
    assert!(chip.contains("look changed, not sent"), "{chip}");
    yard.screen.click("later-branch");
    assert_eq!(yard.picked(), pick("look"));
    assert!(!yard.screen.has("later-branch"));
    yard.screen.type_text("Warmer");

    // Half a sentence stays where it is, also when another page comes between.
    yard.screen.click("branch-game/main");
    yard.screen.click("branch-game/look");
    yard.screen.click("send-changes");
    assert_eq!(yard.asked(), [send("Warmer")]);
    // It didn't go. The words are still there for the next press.
    yard.pretend(|b| {
        b.problem = Some(Problem::Failed {
            heading: "It wasn't sent",
            text: "Nobody is there.\n  git config --global user.name \"Your Name\".".into(),
            decision: None,
        })
    });
    assert_eq!(yard.screen.label("trouble"), "Nobody is there.");
    yard.screen.click("send-changes");
    assert_eq!(yard.asked(), [send("Warmer")]);

    // Nothing to send, nothing to say.
    yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));
    yard.screen.rest();
    yard.pretend(|b| {
        tree(b).tree.changed.clear();
        b.ended += 1;
    });
    assert_eq!(yard.screen.section(), Section::Releases);
    assert!(!yard.screen.has("later-branch"));
}

#[gpui_kit::test]
fn new_commits_wait_until_the_editor_is_closed(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    yard.pretend(|b| {
        tree(b).tree.new = 2;
        tree(b).tree.running = true;
    });
    let line = |yard: &mut Yard<'_>| yard.screen.label("get-state");
    assert!(yard.screen.disabled("get-new"));
    let words = line(&mut yard);
    assert_eq!(
        words,
        "Send your changes and close the editor first, then get them."
    );
    // They would have to be joined with something that is nowhere yet.
    yard.pretend(|b| tree(b).tree.running = false);
    assert!(yard.screen.disabled("get-new"));
    assert!(line(&mut yard).contains("Send your changes first"));
    yard.pretend(|b| {
        tree(b).tree.running = true;
        tree(b).tree.changed.clear();
    });
    assert!(yard.screen.disabled("get-new"));
    yard.screen.click("get-new");
    assert_eq!(yard.asked(), []);
    assert_eq!(line(&mut yard), "Close the editor first, then get them.");
    // Once it is closed, there is nothing more to do first.
    yard.pretend(|b| {
        tree(b).tree.running = false;
        b.ended += 1;
    });
    assert!(!yard.screen.disabled("get-new") && !yard.screen.has("get-state"));
    yard.screen.click("get-new");
    assert_eq!(yard.asked(), [Do::Get(at("look"))]);
}

#[gpui_kit::test]
fn changes_that_dont_fit_have_a_way_out(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    yard.pretend(|b| {
        b.problem = Some(Problem::Conflict {
            files: vec!["world.txt".into()],
        });
        tree(b).tree.side = Some("rampe/look/1".into());
        tree(b).tree.own = 1;
        tree(b).tree.new = 1;
    });
    let text = yard.screen.label("way-out");
    assert!(text.contains("world.txt") && text.contains("Send your changes, then"));
    assert!(yard.screen.disabled("again"), "that would throw them away");
    yard.pretend(|b| tree(b).tree.changed.clear());
    assert!(yard.screen.label("way-out").contains("rampe/look/1"));
    assert_eq!(yard.screen.label("copy-side-text"), "rampe/look/1");
    yard.screen.click("again");
    yard.screen.click("cancel");
    assert_eq!(yard.asked(), []);
    yard.screen.click("again");
    yard.screen.click("ok");
    assert_eq!(yard.asked(), [Do::Again(at("look"))]);

    // A rewritten branch says that instead, and has nothing to get.
    yard.pretend(|b| tree(b).tree.rewritten = true);
    assert!(yard.screen.label("way-out").contains("were replaced"));
    assert!(!yard.screen.has("get-new"));
    // Nobody closes an editor for them.
    yard.pretend(|b| tree(b).tree.running = true);
    assert!(yard.screen.disabled("again"));
}

#[gpui_kit::test]
fn a_refusal_that_a_person_can_overrule_has_a_button(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    let failed = |heading, decision| {
        Some(Problem::Failed {
            heading,
            text: "No.".into(),
            decision: Some(decision),
        })
    };
    let misfit = Misfit {
        file: "bin/lib".into(),
        why: NoFit::Other,
        made_from: vec!["native".into(), "modules/water".into()],
        nearest: None,
    };
    let anyway = Decision::OpenAnyway(misfit);
    yard.pretend(|b| b.problem = failed("It didn't open", anyway));
    // Nobody did anything wrong.
    assert!(yard.screen.has("misfit") && !yard.screen.has("trouble"));
    yard.screen.click("open-anyway");
    let open = Do::Open {
        at: at("look"),
        anyway: true,
    };
    assert_eq!(yard.asked(), [open]);
    yard.screen.rest();

    yard.screen.click("words-area");
    yard.screen.type_text("A film");
    let large = Decision::SendLarge(vec![("film.mov".into(), 200_000_000)]);
    yard.pretend(|b| b.problem = failed("It wasn't sent", large));
    yard.screen.click("send-large");
    let send = Do::Send {
        at: at("look"),
        words: "A film".into(),
        large: true,
    };
    assert_eq!(yard.asked(), [send]);
}

#[gpui_kit::test]
fn a_switch_lets_changes_go_by_themselves(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    assert!(yard.screen.has("words-area"));
    yard.screen.click("project-game");
    yard.screen.click("auto");
    assert_eq!(yard.pass_on(), [Do::SetAuto(id("game"), true)]);
    yard.wait("it went", |d| {
        here(d, "look").is_some_and(|h| h.sent_to().is_some() && h.sent.is_some())
    });
    yard.screen.click("branch-game/look");
    let state = yard.screen.label("sent-state");
    assert!(state.starts_with("By itself, "), "{state}");

    // Nobody is asked for words, and nobody is fetched for them.
    yard.pretend(|b| {
        let path = "look.txt".into();
        let kind = ChangeKind::Changed;
        tree(b).tree.changed = vec![Change { path, kind }];
    });
    assert!(!yard.screen.has("words-area"));
    assert!(yard.screen.label("send-state").contains("Last sent"));
    yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));
    yard.screen.rest();
    yard.pretend(|b| b.ended += 1);
    assert_eq!(yard.screen.section(), Section::Releases);
    assert!(!yard.screen.has("later-branch"));
}

/// Presses `down` that many times in the menu of the branch, and then takes what is there.
fn from_menu(screen: &mut Screen, down: usize) {
    screen.click("more-of-branch");
    screen.with(|window, cx| {
        for _ in 0..down {
            window.press("down", cx);
        }
        window.press("enter", cx);
    });
}

#[gpui_kit::test]
fn a_folder_goes_only_with_everything_sent_and_after_a_question(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    // Three entries can be used. The fourth would be one of those that take something away.
    from_menu(&mut yard.screen, 4);
    assert!(!yard.screen.has("ok"));
    assert_eq!(yard.asked(), [Do::Ask(id("game"))], "the first one again");
    yard.screen.click("project-game");
    assert!(yard.screen.disabled("remove-project"));
    yard.screen.click("branch-game/look");

    yard.desk.send_words("look", "Warmer");
    yard.wait("it is sent", |d| {
        branch(d, "look").is_some_and(|b| b.work.is_none())
            && here(d, "look").is_some_and(|h| h.sent_to().is_some())
    });
    fs::create_dir(yard.scene.path("work/look/out")).unwrap();
    yard.scene.write("work/look/out/cache.txt", "12345");
    let folder = Removable::Folder(at("look"));
    from_menu(&mut yard.screen, 5);
    assert_eq!(yard.pass_on(), [Do::AskToClose(at("look"))]);
    let leaving = yard.question();
    assert_eq!(leaving.target, folder);
    let words = yard.screen.label("question");
    assert!(words.contains("never sent"), "{words}");
    assert!(words.ends_with("out/, 5 B"), "{words}");
    // Whoever types something else and presses Enter hasn't decided that.
    yard.screen.with(|window, cx| window.press("enter", cx));
    assert_eq!(yard.asked(), []);
    assert!(!yard.screen.has("question"));
    // Nobody is called back from another page.
    yard.screen.click("branch-game/main");
    yard.ask(&leaving);
    assert!(!yard.screen.has("question"));
    yard.screen.click("branch-game/look");
    yard.ask(&leaving);
    yard.screen.click("remove");
    assert_eq!(yard.pass_on(), [Do::Close(at("look"), leaving.files)]);
    yard.wait("the folder is gone", |d| {
        branch(d, "look").is_some_and(|b| b.here.is_none() && b.work.is_none())
    });
    assert!(!yard.scene.path("work/look").exists());
    yard.screen.click("project-game");
    yard.screen.click("remove-project");
    assert_eq!(yard.pass_on(), [Do::AskToRemove(id("game"))]);
    let leaving = yard.question();
    assert_eq!(leaving.target, Removable::Project(id("game")));
    let words = yard.screen.label("question");
    assert!(words.ends_with("everything you have sent."), "{words}");
    yard.screen.click("remove");
    assert_eq!(yard.asked(), [Do::Remove(id("game"), Vec::new())]);
}

#[gpui_kit::test]
fn only_folders_are_listed_and_the_rest_waits_behind_a_line(cx: &mut TestAppContext) {
    let mut yard = Yard::open(cx, Scene::added());
    // Without any folder it says where new things are.
    assert_eq!(yard.picked(), Some(Pick::Project(id("game"))));
    let about = yard.screen.label("about-project");
    assert!(about.contains("appear under Releases"), "{about}");
    assert_eq!(yard.screen.label("others-game"), "2 other branches");
    assert!(!yard.screen.has("branch-game/look"));

    // A search finds them, by name and by what was done.
    yard.screen.with(|w, cx| w.press(&shortcut("f"), cx));
    yard.screen.type_text("warmer LIGHT");
    assert!(yard.screen.has("branch-game/look"));
    assert!(!yard.screen.has("branch-game/main") && !yard.screen.has("others-game"));
    yard.screen.click("branch-game/look");
    yard.screen.with(|w, cx| w.press(&shortcut("f"), cx));
    yard.screen.with(|w, cx| w.press(&shortcut("a"), cx));
    yard.screen.with(|w, cx| w.press("backspace", cx));
    // The one on the page stays in the list.
    assert!(yard.screen.has("branch-game/look") && !yard.screen.has("branch-game/main"));
    assert_eq!(yard.screen.label("others-game"), "1 other branch");
    yard.screen.click("others-game");
    assert!(yard.screen.has("branch-game/main") && !yard.screen.has("others-game"));

    yard.desk.opened("main");
    yard.scene.close_editor(0);
    let scene = {
        yard.wait("a folder", |d| {
            branch(d, "main").is_some_and(|b| b.here.is_some() && b.ended == 1)
        });
        yard.scene
    };
    // The next window begins with that.
    let mut yard = Yard::open(cx, scene);
    yard.wait("the folder", |d| here(d, "main").is_some());
    assert!(yard.screen.has("branch-game/main") && !yard.screen.has("branch-game/look"));
}

#[gpui_kit::test]
fn an_editor_that_fails_shows_what_it_printed(cx: &mut TestAppContext) {
    let mut yard = Yard::at_look(cx);
    yard.screen.click("open-branch");
    yard.pass_on();
    yard.wait("it is open", |d| branch(d, "look").unwrap().is_running());
    yard.scene.close_editor(3);
    yard.wait("it failed", |d| {
        matches!(
            branch(d, "look").unwrap().problem,
            Some(Problem::Ended { .. })
        )
    });
    // The page asks for the log by itself.
    let all = yard.screen.asked.take();
    assert_eq!(all, [Intent::Project(Do::ShowLog(Some(at("look"))))]);
    all.into_iter().for_each(|i| yard.desk.engine.send(i));
    yard.wait("its log", |d| d.projects.log.is_some());
    let log = yard.screen.label("log");
    assert!(log.contains("editing "), "{log}");
    assert_eq!(yard.screen.notices(), 0, "the page says it");
}

/// The words that were given to the engine to keep.
fn kept(asked: &[Intent]) -> Vec<&str> {
    let words = asked.iter().filter_map(|intent| match intent {
        Intent::Project(Do::KeepWords(of, words)) if *of == at("look") => Some(words.as_str()),
        _ => None,
    });
    words.collect()
}

#[gpui_kit::test]
fn typed_words_are_there_after_the_window_was_closed(cx: &mut TestAppContext) {
    let scene = {
        let mut yard = Yard::changed(cx);
        yard.screen.click("words-area");
        yard.screen.type_text("Half a");
        yard.screen.asked.take();
        // A crash can come any time, so nobody has to close it for that.
        yard.screen
            .cx
            .executor()
            .advance_clock(Duration::from_secs(2));
        let asked = yard.screen.asked.take();
        assert_eq!(kept(&asked), ["Half a"]);
        yard.screen.type_text(" sentence");
        assert_eq!(kept(&yard.screen.unsaved()), ["Half a sentence"]);
        let close = app::closer(yard.desk.engine.clone(), yard.screen.launcher.clone());
        yard.screen
            .with(|window, cx| assert!(close(window, cx), "and nobody is asked"));
        yard.scene
    };
    let mut yard = Yard::open(cx, scene);
    yard.screen.click("branch-game/look");
    assert_eq!(yard.screen.unsaved(), []);
    yard.screen.click("send-changes");
    assert_eq!(yard.pass_on(), [send("Half a sentence")]);
    yard.wait("it is sent", |d| branch(d, "look").unwrap().said == 1);
    let words = yard
        .scene
        .git("game.git", &["log", "-1", "--format=%s", "rampe/look/1"]);
    assert_eq!(words, "Half a sentence");
    yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));
    assert_eq!(yard.screen.unsaved(), [], "they aren't kept once more");
    assert_eq!(
        yard.scene.projects().draft(&id("game"), "look").unwrap(),
        None
    );
}

#[gpui_kit::test]
fn words_that_nobody_sees_dont_go_along(cx: &mut TestAppContext) {
    let mut yard = Yard::changed(cx);
    yard.screen.click("words-area");
    yard.screen.type_text("Not yet");
    yard.data.projects.all[0].auto = true;
    let data = yard.data.clone();
    yard.screen.show(&data);
    assert!(!yard.screen.has("words-area"));
    yard.screen.click("send-changes");
    assert_eq!(yard.asked(), [send("")]);
    yard.data.projects.all[0].auto = false;
    let data = yard.data.clone();
    yard.screen.show(&data);
    yard.screen.click("send-changes");
    assert_eq!(yard.asked(), [send("Not yet")]);
}
