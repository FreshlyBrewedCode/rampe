//! Releases that are a branch: the inbox of a person who opens what agents made, changes something
//! and sends it back.

use rampe_core::project::{Whereabouts, Worktree};
use rampe_core::store::ReleaseRef;
use rampe_core::{Misfit, NoFit};
use rampe_ui::model::{Mark, Release};
use rampe_ui::project::{
    Adding, At, Branch, Decision, Do, Leaving, Left, NotAdded, Problem, Removable, Stand, Work,
};
use rampe_ui::view::Pick;

use super::projects::Yard;
use super::scene::{Scene, at, branch, here};
use super::*;

fn open(release: &ReleaseRef, anyway: bool) -> Do {
    Do::OpenRelease {
        release: release.clone(),
        at: at("look"),
        anyway,
        words: String::new(),
    }
}

impl<'a> Yard<'a> {
    /// In front of the releases, as somebody comes to them, with what this publishes.
    fn inbox<R>(
        cx: &'a mut TestAppContext,
        scene: Scene,
        publish: impl FnOnce(&Scene) -> R,
    ) -> (Self, R) {
        let made = publish(&scene);
        let mut yard = Self::open(cx, scene);
        yard.wait("how they stand", |d| {
            let is_branch = |r: &&Release| r.details.as_ref().is_some_and(|d| d.checkout.is_some());
            let mut branches = d.releases().iter().filter(is_branch).peekable();
            branches.peek().is_some() && branches.all(|r| d.stand(&r.id).is_some())
        });
        yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));
        assert_eq!(yard.screen.section(), Section::Releases);
        (yard, made)
    }

    fn change(&mut self, change: impl FnOnce(&mut Snapshot)) {
        change(&mut self.data);
        self.screen.show(&self.data);
    }

    /// The line of a release in the list, as it is read aloud.
    fn line(&mut self, title: &str) -> String {
        let place = self.data.releases().iter().position(|r| r.title == title);
        // The first line is the app.
        self.screen.label(("release", place.unwrap() + 1))
    }

    fn state(&mut self) -> String {
        self.screen.label("branch-state")
    }
}

fn look(data: &mut Snapshot) -> &mut Branch {
    let mut branches = data.projects.all[0].branches.iter_mut();
    branches.find(|b| b.at == at("look")).unwrap()
}

fn tree(data: &mut Snapshot) -> &mut Worktree {
    &mut look(data).here.as_mut().unwrap().tree
}

fn release<'a>(data: &'a mut Snapshot, id: &ReleaseRef) -> &'a mut Release {
    let Library::Open(releases) = &mut data.library else {
        panic!("not read");
    };
    releases.iter_mut().find(|r| r.id == *id).unwrap()
}

/// Everything that a normal round needs, without going anywhere else.
#[gpui_kit::test]
fn a_round_needs_only_the_releases(cx: &mut TestAppContext) {
    let (mut yard, one) = Yard::inbox(cx, Scene::added(), |s| {
        s.publish_branch("Warmer light", false)
    });
    assert_eq!(yard.screen.label("title"), "Warmer light");
    assert_eq!(yard.screen.label("branch-of-release"), "look");
    assert_eq!(yard.line("Warmer light"), "Warmer light, not opened yet");
    assert_eq!(yard.screen.label("open-release"), "Open in Godot");
    assert!(
        yard.state().contains("a folder of its own"),
        "{}",
        yard.state()
    );
    // Nothing of a build that there isn't, and nothing that one could do in the folder.
    assert!(!yard.screen.has("primary") && !yard.screen.has(("origin", 0usize)));
    assert!(!yard.screen.has("send-changes") && !yard.screen.has("copy-folder-text"));

    yard.screen.click("open-release");
    assert_eq!(yard.pass_on(), [open(&one, false)]);
    yard.wait("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    assert!(yard.screen.disabled("open-release"));
    assert!(yard.state().starts_with("It is open."));
    assert!(yard.line("Warmer light").contains("open now"));
    assert!(yard.screen.has("copy-folder-text"));

    // They look at something else until the editor ends.
    yard.scene.write("work/look/look.txt", "warmer\n");
    yard.wait("the change", |d| branch(d, "look").unwrap().is_unsent());
    yard.screen.with(|w, cx| w.press(&shortcut("3"), cx));
    yard.screen.rest();
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 1);
    assert_eq!(yard.screen.section(), Section::Releases);
    assert_eq!(yard.screen.selected().as_ref(), Some(&one));
    assert!(yard.line("Warmer light").contains("changes not sent"));
    let file = yard.screen.label(("changed-file", 0usize));
    assert_eq!(file, "look.txt changed");
    // What isn't sent is in nobody's way as long as nothing new comes in.
    assert!(!yard.screen.disabled("open-release"));

    // The cursor is in the field already.
    yard.screen.type_text("Even warmer");
    let send_it = shortcut("enter");
    yard.screen.with(|window, cx| window.press(&send_it, cx));
    let send = Do::Send {
        at: at("look"),
        words: "Even warmer".into(),
        large: false,
    };
    assert_eq!(yard.pass_on(), [send]);
    yard.wait("it is sent", |d| {
        here(d, "look").is_some_and(|h| h.sent_to().is_some())
            && branch(d, "look").unwrap().work.is_none()
    });
    assert_eq!(yard.screen.label("copy-side-text"), "rampe/look/1");
    assert_eq!(yard.line("Warmer light"), "Warmer light, in its folder");

    // The agent goes on in the same branch.
    yard.scene.write("agent/world.txt", "one\ntwo\nfour\n");
    yard.scene.push("look", "Four, not three");
    let two = yard.scene.publish_branch("Four trees", false);
    yard.wait("the next one", |d| {
        d.stand(&two).is_some() && d.release(&two).is_some()
    });
    assert_eq!(yard.line("Four trees"), "Four trees, not opened yet");
    assert_eq!(yard.screen.label("newer-release"), "“Four trees”");
    yard.screen.click("newer-release");
    assert_eq!(yard.screen.selected().as_ref(), Some(&two));
    assert!(!yard.screen.has("newer-release"));
    // What was sent stays in sight, because the folder is the same.
    assert_eq!(yard.screen.label("copy-side-text"), "rampe/look/1");
    yard.screen.click("open-release");
    assert_eq!(yard.pass_on(), [open(&two, false)]);
    yard.wait("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
            && d.release(&two).is_some_and(|r| r.opened)
    });
    assert_eq!(yard.line("Four trees"), "Four trees, open now");
    // Rampe has put both together. That is nothing that somebody still has to send.
    assert!(!yard.screen.has("send-changes"));
    assert_eq!(yard.screen.label("copy-side-text"), "rampe/look/1");
    assert_eq!(yard.line("Warmer light"), "Warmer light, in its folder");
    assert_eq!(yard.scene.read("work/look/world.txt"), "one\ntwo\nfour\n");
    assert_eq!(yard.scene.read("work/look/look.txt"), "warmer\n");
}

/// With the folder at the first release and a second one that nobody has opened.
fn between<'a>(cx: &'a mut TestAppContext, scene: Scene) -> (Yard<'a>, ReleaseRef, ReleaseRef) {
    let (mut yard, one) = Yard::inbox(cx, scene, |s| s.publish_branch("One", false));
    yard.desk.open_release(&one, "look");
    yard.wait("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 1);
    yard.scene.write("agent/world.txt", "one\ntwo\nfour\n");
    yard.scene.push("look", "Four, not three");
    let two = yard.scene.publish_branch("Two", false);
    yard.desk.project(Do::Ask(id("game")));
    yard.wait("the next one", |d| {
        d.stand(&two).is_some_and(|s| s.brings == Some(1)) && d.release(&two).is_some()
    });
    // The first line is the app, and the newest comes after it.
    yard.screen.click(("release", 1usize));
    assert_eq!(yard.screen.selected().as_ref(), Some(&two));
    (yard, one, two)
}

fn change_file(data: &mut Snapshot) {
    tree(data).changed = vec![rampe_core::project::Change {
        path: "look.txt".into(),
        kind: rampe_core::project::ChangeKind::Changed,
    }];
}

#[gpui_kit::test]
fn what_is_in_the_way_is_said_with_the_way_out(cx: &mut TestAppContext) {
    let (mut yard, one, two) = between(cx, Scene::added());
    assert_eq!(yard.state(), "Brings in 1 new commit first.");
    assert!(!yard.screen.disabled("open-release"));

    // What goes on belongs to the one that is being opened, not to the one in the folder.
    yard.change(|d| {
        look(d).work = Some(Work::Opening {
            release: Some(two.clone()),
            step: "getting the new commits".into(),
            stopping: false,
        });
    });
    let opening = |d: &Snapshot, id| d.mark(d.release(id).unwrap());
    assert_eq!(opening(&yard.data, &two), Some(Mark::Busy));
    assert_eq!(opening(&yard.data, &one), Some(Mark::Folder));
    yard.change(|d| look(d).work = None);

    // Changes that aren't sent. They are here too, because the folder is the same.
    yard.change(change_file);
    assert!(!yard.screen.disabled("open-release"));
    let aside = "1 changed file is set aside first. You can bring it back.";
    assert_eq!(yard.state(), aside);
    assert!(yard.screen.has("send-changes") && yard.screen.has("words-area"));
    // In the list they are at the one that they were made in.
    assert_eq!(yard.line("One"), "One, changes not sent");
    assert_eq!(yard.line("Two"), "Two, not opened yet");
    // What was typed about them goes along, but not if they stay where they are.
    yard.screen.click("words-area");
    yard.screen.type_text("Too bright");
    yard.screen.click(("release", 2usize));
    assert_eq!(yard.screen.label("title"), "One");
    assert_eq!(yard.state(), "Already in its folder.");
    yard.screen.click("open-release");
    assert_eq!(yard.asked(), [open(&one, false)]);
    yard.screen.click("newer-release");
    yard.screen.click("open-release");
    let with_words = Do::OpenRelease {
        release: two.clone(),
        at: at("look"),
        anyway: false,
        words: "Too bright".into(),
    };
    assert_eq!(yard.asked(), [with_words]);

    yard.change(|d| tree(d).running = true);
    assert!(yard.state().contains("Close the editor first"));
    assert!(yard.screen.disabled("open-release"));
    yard.change(|d| {
        tree(d).running = false;
        tree(d).changed.clear();
    });
    assert!(!yard.screen.disabled("open-release"));

    // New commits that don't fit.
    yard.change(|d| {
        tree(d).side = Some("rampe/look/1".into());
        tree(d).own = 1;
        let look = look(d);
        look.problem = Some(Problem::Conflict {
            files: vec!["world.txt".into()],
        });
        look.problem_of = Some(two.clone());
    });
    assert!(yard.screen.disabled("open-release"));
    assert!(yard.screen.label("way-out").contains("world.txt"));
    yard.screen.click("again");
    yard.screen.click("ok");
    assert_eq!(yard.asked(), [Do::Again(at("look"))]);

    // The person's own commits on a branch that goes on from somewhere else now. The press does
    // what starting again would, so there is one button for it.
    yard.change(|d| {
        tree(d).rewritten = true;
        look(d).problem = None;
    });
    assert!(!yard.screen.disabled("open-release") && !yard.screen.has("way-out"));
    assert!(yard.state().contains("stays on rampe/look/1"));
    // Somebody has tried, and nobody could tell what was sent.
    yard.change(|d| look(d).problem = Some(Problem::Rewritten));
    assert!(yard.screen.disabled("open-release"));
    assert!(yard.screen.label("way-out").contains("were replaced"));

    // No release with the compiled file. That is about the one that was opened.
    let misfit = Misfit {
        file: "bin/lib".into(),
        why: NoFit::Other,
        made_from: vec!["native".into()],
        nearest: None,
    };
    yard.change(|d| {
        tree(d).rewritten = false;
        tree(d).own = 0;
        let look = look(d);
        look.problem = Some(Problem::Failed {
            heading: "No release fits this branch yet",
            text: "No.".into(),
            decision: Some(Decision::OpenAnyway(misfit)),
        });
        look.problem_of = Some(one.clone());
        look.opened = Some(one.clone());
    });
    assert!(!yard.screen.has("misfit"), "the next one can have it");
    let told = yard.screen.notices();
    assert_eq!(told, 1, "it is on no page that is open");
    yard.change(|d| {
        look(d).problem_of = Some(two.clone());
        look(d).opened = Some(two.clone());
    });
    assert!(yard.screen.has("misfit"));
    assert!(yard.state().ends_with("Opening it again looks for one."));
    // Nothing is set aside before it is known whether it opens, so that is still to come.
    yard.change(change_file);
    let both =
        "Opening it again looks for one. 1 changed file is set aside first. You can bring it back.";
    assert!(yard.state().ends_with(both), "{}", yard.state());
    yard.change(|d| tree(d).changed.clear());
    yard.screen.click("open-anyway");
    assert_eq!(yard.asked(), [open(&two, true)]);

    // Git or the network, in the words of core.
    yard.change(|d| {
        look(d).problem = Some(Problem::Failed {
            heading: "It didn't open",
            text: "Nobody is there.".into(),
            decision: None,
        });
    });
    assert_eq!(yard.screen.label("trouble"), "Nobody is there.");
    assert!(!yard.screen.disabled("open-release"), "for another attempt");
    assert_eq!(yard.screen.notices(), told, "the page says it");
}

#[gpui_kit::test]
fn a_release_that_its_branch_has_left_behind_says_so(cx: &mut TestAppContext) {
    let (mut yard, _, two) = between(cx, Scene::added());
    let stand = |d: &mut Snapshot, commit| {
        let stand = d.projects.stands.get_mut(&two).unwrap();
        (stand.commit, stand.how) = (commit, None);
    };
    yard.change(|d| stand(d, Whereabouts::NotOnBranch));
    assert!(!yard.screen.has("open-release"));
    let text = yard.screen.label("not-as-branch");
    assert!(text.contains("“look” was rewritten since"), "{text}");
    yard.screen.click("open-as-it-is");
    let open = Do::Open {
        at: at("look"),
        anyway: false,
    };
    assert_eq!(yard.asked(), [open]);
    // Where that shows how it goes.
    assert_eq!(yard.picked(), Some(Pick::Branch(at("look"))));
    yard.screen.with(|w, cx| w.press(&shortcut("1"), cx));

    // A folder that is behind has to start again.
    yard.change(|d| tree(d).rewritten = true);
    assert!(!yard.screen.has("open-as-it-is"));
    yard.change(change_file);
    yard.screen.click("again");
    yard.screen.click("ok");
    let get = Do::Get {
        at: at("look"),
        words: String::new(),
    };
    assert_eq!(yard.asked(), [get], "which sets them aside");
    yard.change(|d| tree(d).changed.clear());
    yard.screen.click("again");
    yard.screen.click("ok");
    assert_eq!(yard.asked(), [Do::Again(at("look"))]);

    yard.change(|d| stand(d, Whereabouts::OnNoBranch));
    let text = yard.screen.label("not-as-branch");
    assert!(text.contains("push “look”"), "{text}");
    assert!(!yard.screen.has("again") && !yard.screen.has("open-as-it-is"));
}

/// What the folder has already doesn't need the branch.
#[gpui_kit::test]
fn a_release_in_its_folder_opens_also_if_its_branch_has_left_it_behind(cx: &mut TestAppContext) {
    let (mut yard, one, _) = between(cx, Scene::added());
    yard.change(|d| {
        d.projects.stands.get_mut(&one).unwrap().commit = Whereabouts::OnNoBranch;
        tree(d).gone = true;
    });
    yard.screen.click(("release", 2usize));
    assert_eq!(yard.screen.label("title"), "One");
    assert!(!yard.screen.has("not-as-branch"));
    assert!(yard.state().starts_with("Already in its folder."));
    assert!(yard.screen.label("gone").contains("What is here stays"));
    assert_eq!(yard.line("One"), "One, in its folder");
    yard.screen.click("open-release");
    assert_eq!(yard.asked(), [open(&one, false)]);

    // While there is one, somebody can also go on with what it is now.
    yard.change(|d| {
        d.projects.stands.get_mut(&one).unwrap().commit = Whereabouts::NotOnBranch;
        (tree(d).gone, tree(d).rewritten) = (false, true);
    });
    let text = yard.screen.label("not-as-branch");
    assert!(text.contains("Your folder still has them."), "{text}");
    assert!(!yard.screen.disabled("open-release") && !yard.screen.disabled("again"));
    // With own commits that is said once, together with where they are.
    yard.change(|d| tree(d).own = 1);
    assert!(!yard.screen.has("not-as-branch"));
    assert!(yard.screen.label("way-out").contains("were replaced"));
    assert!(!yard.screen.disabled("open-release"));
}

/// Without a branch there is nothing to start again from.
#[gpui_kit::test]
fn where_the_branch_is_gone_the_folder_makes_room(cx: &mut TestAppContext) {
    let (mut yard, _, two) = between(cx, Scene::added());
    let conflict = Problem::Conflict {
        files: vec!["world.txt".into()],
    };
    let leaving = Leaving {
        target: Removable::Folder(at("look")),
        files: Vec::new(),
        changes: Vec::new(),
    };
    for problem in [conflict, Problem::Rewritten] {
        yard.change(|d| {
            tree(d).side = Some("rampe/look/1".into());
            (tree(d).own, tree(d).gone) = (1, true);
            look(d).problem = Some(problem.clone());
            look(d).problem_of = Some(two.clone());
            change_file(d);
        });
        assert!(yard.screen.disabled("open-release"));
        assert!(!yard.screen.has("again") && !yard.screen.has("gone"));
        let text = yard.screen.label("way-out");
        assert!(text.contains("Send your changes if somebody"), "{text}");
        assert!(text.contains("stays on rampe/look/1"), "{text}");
        // The question lists them. For commits there would be no way back.
        assert!(!yard.screen.disabled("remove-folder"));
        yard.change(|d| tree(d).unsent_work = 1);
        assert!(yard.screen.disabled("remove-folder"));
        yard.change(|d| {
            tree(d).unsent_work = 0;
            tree(d).changed.clear();
        });
        assert!(yard.screen.label("way-out").contains("Remove the folder"));
        yard.screen.click("remove-folder");
        assert_eq!(yard.asked(), [Do::AskToClose(at("look"))]);
        // The question comes to this page.
        yard.ask(&leaving);
        yard.screen.click("remove");
        assert_eq!(
            yard.asked(),
            [Do::Close(at("look"), Vec::new(), Vec::new())]
        );
    }
    // Whoever has gone to another release isn't called back.
    yard.screen.click(("release", 2usize));
    yard.change(|d| d.projects.stands.clear());
    yard.ask(&leaving);
    assert!(!yard.screen.has("question"));
}

#[gpui_kit::test]
fn a_release_without_its_project_leads_to_the_question(cx: &mut TestAppContext) {
    let (mut yard, one) = Yard::inbox(cx, Scene::new(), |s| s.publish_branch("One", false));
    let url = "https://example.com/somebody/game.git";
    yard.change(|d| {
        let details = release(d, &one).details.as_mut().unwrap();
        let checkout = details.checkout.as_mut().unwrap();
        // The one of this test is a path, and nobody publishes that.
        assert_eq!(checkout.repository, None);
        checkout.repository = Some(url.parse().unwrap());
    });
    assert!(!yard.screen.has("open-release") && !yard.screen.has("primary"));
    let text = yard.screen.label("not-as-branch");
    assert!(text.contains("isn't added here"), "{text}");
    yard.screen.click("add-its-project");
    let question = yard.screen.label("question");
    assert!(question.contains(url), "{question}");
    // Whoever only gets rid of it has agreed to nothing.
    yard.screen.with(|window, cx| window.press("enter", cx));
    assert_eq!(yard.asked(), []);
    if yard.screen.has("question") {
        yard.screen.click("cancel");
    }
    assert_eq!(yard.asked(), []);
    yard.screen.click("add-its-project");
    yard.screen.click("add");
    let add = Do::Add {
        name: id("game"),
        url: url.parse().unwrap(),
        dir: None,
    };
    assert_eq!(yard.asked(), [add]);

    // How it goes is said here, and what came of it.
    yard.change(|d| {
        d.projects.adding = Some(Adding {
            name: id("game"),
            url: url.into(),
            how_far: Some("45%".into()),
            stopping: false,
        });
    });
    assert_eq!(yard.screen.label("adding"), "Getting game · 45%");
    assert!(yard.screen.label("not-as-branch").contains("After that"));
    assert!(!yard.screen.has("add-its-project"));
    yard.change(|d| {
        d.projects.adding = None;
        d.projects.not_added = Some(NotAdded {
            url: url.into(),
            reason: "Nobody is there.".into(),
        });
    });
    assert_eq!(yard.screen.label("trouble"), "Nobody is there.");
    assert_eq!(yard.screen.notices(), 0);
    assert_eq!(yard.screen.section(), Section::Releases);

    // With no address, somebody has to ask for it.
    yard.change(|d| {
        let details = release(d, &one).details.as_mut().unwrap();
        details.checkout.as_mut().unwrap().repository = None;
        d.projects.not_added = None;
    });
    assert!(yard.screen.label("not-as-branch").contains("Ask whoever"));
    yard.screen.click("add-its-project");
    assert_eq!(yard.picked(), Some(Pick::Add));
    assert!(yard.screen.has("address"));
}

#[gpui_kit::test]
fn a_build_stays_beside_the_branch(cx: &mut TestAppContext) {
    let (mut yard, one) = Yard::inbox(cx, Scene::added(), |s| s.publish_branch("One", true));
    assert_eq!(yard.screen.label("open-release"), "Open in Godot");
    yard.screen.click("action-play");
    let play = Intent::Play {
        release: one.clone(),
        action: id("play"),
        variant: None,
    };
    let asked = yard.screen.asked();
    assert_eq!(asked, [play]);

    // One that has to come from a server first.
    yard.change(|d| release(d, &one).state = State::Available);
    assert!(!yard.screen.has("action-play"));
    yard.screen.click("primary");
    assert_eq!(yard.screen.asked(), [Intent::Download(one.clone())]);
    assert!(yard.screen.label("build-state").contains("The download is"));
    yard.change(|d| release(d, &one).state = State::Ready);

    // Two buttons with one name would be one too many.
    yard.change(|d| {
        let details = release(d, &one).details.as_mut().unwrap();
        details.actions[0].label = "Open in Godot".into();
    });
    assert!(yard.screen.has("open-release") && !yard.screen.has("action-play"));
    // Without the project, it is the one that is left.
    yard.change(|d| {
        d.projects.all.clear();
        let nowhere = Stand::nowhere(Whereabouts::NoProject);
        d.projects.stands.insert(one.clone(), nowhere);
    });
    assert!(!yard.screen.has("open-release"));
    assert_eq!(yard.screen.label("primary"), "Open in Godot");
    assert!(yard.screen.label("not-as-branch").contains("isn't added"));
}

#[gpui_kit::test]
fn an_editor_that_closes_takes_nobody_away_from_typing(cx: &mut TestAppContext) {
    let (mut yard, _, two) = between(cx, Scene::added());
    yard.change(|d| {
        change_file(d);
        tree(d).running = true;
    });
    yard.screen.with(|w, cx| w.press(&shortcut("3"), cx));
    yard.screen.with(|w, cx| w.press("down", cx));
    let end = |d: &mut Snapshot| {
        tree(d).running = false;
        look(d).ended += 1;
    };
    yard.change(end);
    assert_eq!(yard.screen.section(), Section::Runs, "somebody is at it");
    // It is called as in the list.
    let chip = yard.screen.label("later-branch");
    assert!(chip.contains("changed, not sent"), "{chip}");
    yard.screen.click("later-branch");
    // The one that the folder is at, not the newest.
    assert_eq!(yard.screen.section(), Section::Releases);
    assert_ne!(yard.screen.selected().as_ref(), Some(&two));
    yard.screen.type_text("Warmer");
    yard.screen.click("send-changes");
    let words = |all: Vec<Do>| match &all[..] {
        [Do::Send { words, .. }] => words.clone(),
        other => panic!("{other:?}"),
    };
    let asked = yard.asked();
    assert_eq!(words(asked), "Warmer");

    // A search that somebody typed stays as it is.
    yard.screen.with(|w, cx| w.press(&shortcut("f"), cx));
    yard.screen.type_text("Two");
    yard.screen.with(|w, cx| w.press(&shortcut("3"), cx));
    yard.screen.rest();
    yard.change(end);
    assert_eq!(yard.screen.section(), Section::Projects);
    assert_eq!(yard.picked(), Some(Pick::Branch(at("look"))));
    // It is called by the title of its newest release there too.
    assert_eq!(yard.screen.label("title"), "Two");
    assert_eq!(yard.screen.label("name-of-branch"), "look");
    yard.screen.click("release-of-branch");
    assert_eq!(yard.screen.selected().as_ref(), Some(&two));
}

#[gpui_kit::test]
fn the_list_shows_what_nobody_has_opened(cx: &mut TestAppContext) {
    let (mut yard, ids) = Yard::inbox(cx, Scene::added(), |s| {
        let one = s.publish_branch("One", false);
        let two = s.publish_branch("Two", false);
        s.git("agent", &["switch", "--quiet", "main"]);
        let main = s.publish_branch("Main", false);
        s.publish("Plain");
        [one, two, main]
    });
    let new = |yard: &mut Yard<'_>| {
        let titles = ["One", "Two", "Main", "Plain"];
        let new = titles.map(|title| yard.line(title).contains("not opened yet"));
        new.map(u8::from)
    };
    // The newest of each branch, and of the app without one. The rest is only older.
    assert_eq!(new(&mut yard), [0, 1, 1, 1]);
    yard.change(|d| release(d, &ids[0]).opened = true);
    assert_eq!(new(&mut yard), [0, 1, 1, 1]);
    yard.change(|d| release(d, &ids[1]).opened = true);
    assert_eq!(new(&mut yard), [0, 0, 1, 1]);
    // Whoever has it in the folder has seen it, however it came there.
    yard.change(|d| {
        d.projects.stands.get_mut(&ids[2]).unwrap().brings = Some(0);
    });
    assert_eq!(new(&mut yard), [0, 0, 0, 1]);
    // After some weeks nothing is new any more.
    yard.screen.view(|view, _, _| {
        let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(24 * 15);
        view.set_clock(move || later);
    });
    yard.change(|_| {});
    assert_eq!(new(&mut yard), [0, 0, 0, 0]);
}

#[gpui_kit::test]
fn a_release_can_be_opened_before_anybody_has_heard_of_its_branch(cx: &mut TestAppContext) {
    let (mut yard, one) = Yard::inbox(cx, Scene::added(), |s| {
        s.git("agent", &["switch", "--quiet", "-c", "moss"]);
        s.write("agent/look.txt", "moss\n");
        s.push("moss", "Moss");
        s.publish_branch("Moss", false)
    });
    assert_eq!(yard.data.stand(&one).unwrap().commit, Whereabouts::NotHere);
    assert!(yard.data.projects.branch(&at("moss")).is_none());
    // The words of the app are known from the other branches.
    assert_eq!(yard.screen.label("open-release"), "Open in Godot");
    assert!(yard.state().contains("from the repository"));
    yard.screen.click("open-release");
    let asked = yard.pass_on();
    let moss: At = at("moss");
    assert!(matches!(&asked[..], [Do::OpenRelease { at, .. }] if *at == moss));
    yard.wait("it begins", |d| {
        branch(d, "moss").is_some_and(|b| b.work.is_some())
    });
    assert!(yard.screen.has("stop-opening"));
    yard.wait("it is open", |d| {
        branch(d, "moss").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    assert_eq!(yard.line("Moss"), "Moss, open now");
}

/// One press sets aside what is in the way, brings the release in and opens it.
#[gpui_kit::test]
fn the_next_release_needs_one_press_whatever_was_changed(cx: &mut TestAppContext) {
    let (mut yard, _, two) = between(cx, Scene::added());
    yard.scene.write("work/look/look.txt", "mine\n");
    yard.wait("the change", |d| branch(d, "look").unwrap().is_unsent());
    assert!(yard.state().starts_with("1 changed file is set aside"));
    yard.screen.click("words-area");
    yard.screen.type_text("Too bright");
    yard.screen.click("open-release");
    let asked = yard.pass_on();
    assert!(matches!(&asked[..], [Do::OpenRelease { words, .. }] if words == "Too bright"));
    yard.wait("it is open", |d| {
        branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none())
    });
    assert_eq!(yard.scene.read("work/look/look.txt"), "warm\n");
    assert_eq!(yard.scene.read("work/look/world.txt"), "one\ntwo\nfour\n");
    // Nothing is left to send, and nothing in the list says so.
    assert!(!yard.screen.has("send-changes") && !yard.screen.has("words-area"));
    assert_eq!(yard.line("Two"), "Two, open now");
    let aside = here(&yard.data, "look").unwrap().kept_aside().next();
    let id = aside.unwrap().id.clone();
    let about = yard.screen.label(format!("aside-{id}"));
    assert!(about.ends_with("· 1 file"), "{about}");
    // While the editor is open it stays there, and the page says why.
    let back = format!("bring-back-{id}");
    assert!(yard.screen.disabled(back.clone()));
    assert_eq!(yard.screen.label("aside-off"), "Close the editor first.");
    yard.screen.click(back.clone());
    assert_eq!(yard.asked(), []);
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 2);
    assert_eq!(yard.line("Two"), "Two, in its folder");
    yard.screen.click(back.clone());
    assert_eq!(yard.pass_on(), [Do::BringBack(at("look"), id)]);
    yard.wait("it is back", |d| {
        let look = branch(d, "look").unwrap();
        look.is_unsent() && look.work.is_none()
    });
    assert_eq!(yard.scene.read("work/look/look.txt"), "mine\n");
    assert!(!yard.screen.has(back) && !yard.screen.has("aside-state"));
    assert_eq!(yard.screen.selected().as_ref(), Some(&two));
    // The words came back with it.
    yard.screen.click("send-changes");
    let asked = yard.asked();
    assert!(matches!(&asked[..], [Do::Send { words, .. }] if words == "Too bright"));
}

#[gpui_kit::test]
fn the_page_says_what_became_of_work_that_didnt_fit(cx: &mut TestAppContext) {
    let (mut yard, _, _) = between(cx, Scene::added());
    assert!(!yard.screen.has("left"));
    let left = |side: Option<&str>| Left {
        side: side.map(str::to_owned),
        aside: true,
    };
    yard.change(|d| look(d).left = Some(left(Some("rampe/look/1"))));
    let text = yard.screen.label("left");
    assert!(text.contains("rampe/look/1") && text.contains("set aside below"));
    assert_eq!(yard.screen.label("copy-left-text"), "rampe/look/1");
    yard.change(|d| look(d).left = Some(left(None)));
    assert!(!yard.screen.has("copy-left-text"));
    assert!(yard.screen.label("left").contains("all of it is set aside"));
}

/// The error isn't all that has happened.
#[gpui_kit::test]
fn a_release_that_didnt_open_says_where_the_changes_are(cx: &mut TestAppContext) {
    let (mut yard, _, two) = between(cx, Scene::added());
    yard.change(|d| {
        look(d).problem = Some(Problem::Failed {
            heading: "It didn't open",
            text: "There is no such program.".into(),
            decision: None,
        });
        look(d).problem_of = Some(two.clone());
    });
    assert!(!yard.screen.has("aside-all-the-same"));
    yard.change(|d| look(d).aside_all_the_same = true);
    let text = yard.screen.label("aside-all-the-same");
    assert!(text.contains("set aside already"), "{text}");
}

/// The menu of a release has it too, because the folder is the same.
#[gpui_kit::test]
fn the_menu_of_a_release_sets_aside(cx: &mut TestAppContext) {
    let (mut yard, _, _) = between(cx, Scene::added());
    let from_menu = |yard: &mut Yard<'_>, down: usize| {
        yard.screen.click("more");
        yard.screen.with(|window, cx| {
            (0..down).for_each(|_| window.press("down", cx));
            window.press("enter", cx);
        });
    };
    yard.change(|d| {
        change_file(d);
        tree(d).log = None;
    });
    // After the one that shows the folder.
    from_menu(&mut yard, 2);
    let set_aside = Do::SetAside {
        at: at("look"),
        words: String::new(),
    };
    assert_eq!(yard.asked(), [set_aside]);
    // It can't be picked while the editor is open.
    yard.change(|d| tree(d).running = true);
    from_menu(&mut yard, 2);
    let is_aside = |what: &Do| matches!(what, Do::SetAside { .. });
    assert!(!yard.asked().iter().any(is_aside));
}

/// `scripts/prove-macos` goes the same way on a Mac and clicks at places, because it knows no names.
#[gpui_kit::test]
fn the_places_that_the_mac_run_clicks_are_the_buttons(cx: &mut TestAppContext) {
    let (mut yard, _, _) = between(cx, Scene::added());
    // As wide as the screen of that machine, which is less than the window would like.
    let window = yard.screen.window.into();
    let wide = gpui_kit::size(px(1024.), px(1400.));
    yard.screen.cx.simulate_window_resize(window, wide);
    let is_open =
        |d: &Snapshot| branch(d, "look").is_some_and(|b| b.is_running() && b.work.is_none());
    let rests = |d: &Snapshot, changed| {
        let look = branch(d, "look").unwrap();
        look.work.is_none() && look.here.as_ref().unwrap().tree.changed.len() == changed
    };
    #[track_caller]
    fn is_at(yard: &mut Yard<'_>, id: impl Into<gpui_kit::ElementId>, x: f32, y: f32) {
        let bounds = yard.screen.with(|window, _| window.find(id).bounds());
        assert!(
            bounds.contains(&gpui_kit::point(px(x), px(y))),
            "{bounds:?}"
        );
        // The window there is as high as it is by itself.
        assert!(bounds.bottom() < px(740.), "{bounds:?}");
    }
    // Something was sent before, so both are put together.
    yard.scene.write("work/look/look.txt", "thick\n");
    yard.wait("the change", |d| rests(d, 1));
    yard.desk.send_words("look", "Thicker");
    yard.wait("it is sent", |d| {
        rests(d, 0) && here(d, "look").unwrap().sent_to().is_some()
    });
    is_at(&mut yard, "open-release", 395., 200.);
    yard.screen.click("open-release");
    yard.pass_on();
    yard.wait("the second one", is_open);
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 2);

    yard.scene.write("work/look/look.txt", "huge\n");
    yard.wait("the next change", |d| rests(d, 1));
    yard.scene.write("agent/nettle.txt", "sharp\n");
    yard.scene.push("look", "Nettle");
    let three = yard.scene.publish_branch("Nettles", false);
    yard.desk.project(Do::Ask(id("game")));
    yard.wait("the third one", |d| {
        d.stand(&three).is_some_and(|s| s.brings == Some(1)) && d.release(&three).is_some()
    });
    yard.screen.click(("release", 1usize));
    assert!(yard.state().contains("set aside first"), "{}", yard.state());
    is_at(&mut yard, "open-release", 395., 200.);
    yard.screen.click("open-release");
    yard.pass_on();
    yard.wait("it is open", is_open);
    yard.scene.close_editor(0);
    yard.wait("it is closed", |d| branch(d, "look").unwrap().ended == 3);

    // Nobody may take the side branch for the whole of it.
    let sent = |yard: &mut Yard<'_>| yard.screen.label("sent-state");
    assert!(sent(&mut yard).contains("apart from what is set aside"));
    let aside = here(&yard.data, "look").unwrap().kept_aside().next();
    let back = format!("bring-back-{}", aside.unwrap().id);
    is_at(&mut yard, back.clone(), 380., 390.);
    yard.screen.click(back);
    yard.pass_on();
    yard.wait("it is back", |d| rests(d, 1));
    let line = ("changed-file", 0usize);
    yard.screen.with(|window, cx| window.hover(line, cx));
    is_at(&mut yard, ("discard-file", 0usize), 896., 318.);
    yard.screen.click(("discard-file", 0usize));
    yard.pass_on();
    yard.wait("it is gone", |d| rests(d, 0));
    // The letters of a test are wider than the real ones. This is on the button with both.
    is_at(&mut yard, "undo-discard", 493., 283.);
    assert!(sent(&mut yard).contains("What you have sent is there."));
    yard.screen.click("undo-discard");
    yard.pass_on();
    yard.wait("it is back again", |d| rests(d, 1));
    assert_eq!(yard.scene.read("work/look/look.txt"), "huge\n");
}
