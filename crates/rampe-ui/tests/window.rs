//! The window without a display: real components, clicks and keys, on real temporary stores.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use common::{Desk, Machine, action, id, state, there, variant};
use gpui_kit::{
    AppContext, Context, ElementId, Entity, TestAppContext, Window, WindowHandle,
    base::Root,
    component::{ActiveTheme, Theme, ThemeMode},
    px, size,
    test::TestWindowExt,
};
use rampe_core::link::Link;
use rampe_core::model::Target;
use rampe_core::store::ReleaseRef;
use rampe_ui::app;
use rampe_ui::model::{Intent, Library, Sending, Server, Snapshot, State, Where};
use rampe_ui::view::{Launcher, Section};

/// A window, what it asked for, and the engine behind it. Intents reach the engine only when a
/// test passes them on, so that a test sees that nothing else happened.
struct Screen<'a> {
    cx: &'a mut TestAppContext,
    window: WindowHandle<Root>,
    launcher: Entity<Launcher>,
    asked: Rc<RefCell<Vec<Intent>>>,
}

impl<'a> Screen<'a> {
    fn open(cx: &'a mut TestAppContext) -> Self {
        cx.update(app::prepare);
        let asked = Rc::<RefCell<Vec<Intent>>>::default();
        let list = asked.clone();
        let mut launcher = None;
        let window = cx.open_window(size(px(1080.), px(1400.)), |window, cx| {
            let send = Rc::new(move |intent| list.borrow_mut().push(intent));
            let view = cx.new(|cx| Launcher::new(send, window, cx));
            launcher = Some(view.clone());
            Root::new(view, window, cx)
        });
        Screen {
            cx,
            window,
            launcher: launcher.unwrap(),
            asked,
        }
    }

    fn with<R>(&mut self, act: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R) -> R {
        let result = self.cx.update_window(self.window.into(), |_, window, cx| {
            window.render_frame(cx);
            let result = act(window, cx);
            window.render_frame(cx);
            result
        });
        self.cx.run_until_parked();
        result.unwrap()
    }

    fn view(&mut self, act: impl FnOnce(&mut Launcher, &mut Window, &mut Context<Launcher>)) {
        let launcher = self.launcher.clone();
        self.with(|window, cx| launcher.update(cx, |view, cx| act(view, window, cx)));
    }

    fn show(&mut self, data: &Snapshot) {
        self.view(|view, window, cx| view.show(data.clone(), window, cx));
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        self.with(|window, cx| window.click(id, cx));
    }

    fn type_text(&mut self, text: &str) {
        self.with(|window, cx| window.input(text, cx));
    }

    fn label(&mut self, id: impl Into<ElementId>) -> String {
        self.with(|window, _| window.find(id).label().unwrap_or_default().to_owned())
    }

    fn has(&mut self, id: impl Into<ElementId>) -> bool {
        self.with(|window, _| window.try_find(id).is_some())
    }

    fn disabled(&mut self, id: impl Into<ElementId>) -> bool {
        self.with(|window, _| window.find(id).disabled() == Some(true))
    }

    fn selected(&mut self) -> Option<ReleaseRef> {
        self.launcher
            .read_with(self.cx, |view, _| view.selected_release().cloned())
    }

    fn section(&mut self) -> Section {
        self.launcher.read_with(self.cx, |view, _| view.section())
    }

    /// What was asked for since the last time, without looking at logs and sizes.
    fn asked(&mut self) -> Vec<Intent> {
        let mut asked = self.asked.take();
        asked.retain(|i| !matches!(i, Intent::ShowLog(_) | Intent::Measure));
        asked
    }
}

fn open_data(machine: &Machine, releases: usize) -> (Desk, Snapshot) {
    let mut desk = Desk::at(machine.root());
    let measured = |d: &Snapshot| d.storage.first().is_some_and(|p| p.kept.is_some());
    let data = desk.until("the releases", |d| {
        d.releases().len() == releases && measured(d)
    });
    (desk, data)
}

#[gpui_kit::test]
fn play_starts_the_chosen_variant(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    let (mut desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert_eq!(screen.label("title"), "Painted garden");
    assert_eq!(screen.label("primary"), "Play");
    screen.click(("variant", 2usize));
    screen.click("primary");
    let play = Intent::Play {
        release: release.clone(),
        action: id("play"),
        variant: Some(id("flat")),
    };
    let asked = screen.asked();
    assert_eq!(asked, [play]);

    asked.into_iter().for_each(|i| desk.engine.send(i));
    let ended = |d: &Snapshot| d.all_runs().first().is_some_and(|r| !r.is_running());
    let data = desk.until("ended", ended);
    screen.show(&data);
    assert_eq!(screen.label("card"), "Finished");
    let run = machine.store.runs().unwrap().remove(0);
    assert_eq!(run.variant, Some(id("flat")));

    // The note belongs to the run, and only a saved one is gone from the drafts.
    screen.click("note-area");
    screen.type_text("Slower, please.");
    screen.click("save-note");
    let asked = screen.asked();
    let save = Intent::SaveNote(run.run.clone(), "Slower, please.".into());
    assert_eq!(asked.last(), Some(&save));
    assert!(
        screen.launcher.read_with(screen.cx, |v, _| v.unsaved()) == [save.clone()],
        "kept until the store has it"
    );
    desk.engine.send(save);
    let noted = |d: &Snapshot| d.all_runs()[0].note == "Slower, please.";
    let data = desk.until("noted", noted);
    screen.show(&data);
    assert!(
        screen
            .launcher
            .read_with(screen.cx, |v, _| v.unsaved().is_empty())
    );
    assert!(screen.disabled("save-note"));
}

fn publish_parts(machine: &Machine, parts: &[String], revision: Option<&str>) -> ReleaseRef {
    let target = Target::current();
    let parts = parts.concat();
    let release = machine.publish_parts("Two looks", target.as_str(), b"x", &parts, revision);
    ReleaseRef::from(&release)
}

fn play(release: &ReleaseRef, action: &str, variant: Option<&str>) -> Intent {
    Intent::Play {
        release: release.clone(),
        action: id(action),
        variant: variant.map(id),
    }
}

#[gpui_kit::test]
fn a_default_variant_is_picked_already(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let parts = [
        action("play", "Play", "default_variant = \"split\""),
        action("bench", "Benchmark", "hidden = true"),
        variant("shelf", "Shelf", ""),
        variant("split", "Split", ""),
        variant("long", "Long", "actions = [\"bench\"]"),
    ];
    let release = publish_parts(&machine, &parts, Some("dusk-study 4f2a1c9"));
    let (_desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    // Published outside of a repository, so there is no commit that packaged it.
    assert_eq!(screen.label(("origin", 0usize)), "dusk-study 4f2a1c9");
    assert!(screen.label(("origin", 1usize)).starts_with("version 20"));
    assert!(!screen.has(("origin", 2usize)));
    // There is no choice without a variant, none that isn't for Play, and no hidden button.
    assert!(!screen.has(("variant", 2usize)) && !screen.has("action-bench"));
    screen.click("primary");
    assert_eq!(screen.asked(), [play(&release, "play", Some("split"))]);
    screen.click(("variant", 0usize));
    screen.click("primary");
    assert_eq!(screen.asked(), [play(&release, "play", Some("shelf"))]);
}

#[gpui_kit::test]
fn a_required_variant_has_to_be_picked(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let parts = [
        action("play", "Play", "requires_variant = true"),
        action("tour", "Camera tour", "requires_variant = true"),
        action("about", "Credits", ""),
        variant("shelf", "Shelf", "actions = [\"play\", \"tour\"]"),
        variant("split", "Split", "actions = [\"play\", \"tour\"]"),
    ];
    let release = publish_parts(&machine, &parts, None);
    let (mut desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert!(!screen.has(("origin", 1usize)));
    assert!(screen.disabled("primary") && screen.disabled("action-tour"));
    assert!(screen.label("state").contains("Pick a variant"));
    screen.click("primary");
    screen.click("action-tour");
    screen.with(|window, cx| {
        window.press("enter", cx);
        window.press("space", cx);
    });
    assert_eq!(screen.asked(), []);
    // One that has no variants doesn't wait for a pick, and doesn't take one along.
    screen.click(("variant", 1usize));
    screen.click("action-about");
    assert_eq!(screen.asked(), [play(&release, "about", None)]);
    screen.click("action-tour");
    assert_eq!(screen.asked(), [play(&release, "tour", Some("split"))]);
    screen.click("primary");
    assert_eq!(screen.asked(), [play(&release, "play", Some("split"))]);

    // The engine doesn't rely on the buttons.
    desk.engine.send(play(&release, "play", None));
    let refused = |d: &Snapshot| d.release(&release).is_some_and(|r| r.problem.is_some());
    let data = desk.until("the reason", refused);
    let problem = data.release(&release).unwrap().problem.clone().unwrap();
    assert!(problem.text.contains("needs a variant"), "{problem:?}");
    assert!(machine.store.runs().unwrap().is_empty());
}

#[gpui_kit::test]
fn buttons_with_other_variants_have_their_own_choice(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let parts = [
        action("play", "Play", "default_variant = \"split\""),
        action("tour", "Camera tour", "requires_variant = true"),
        variant("split", "Split", "actions = [\"play\"]"),
        variant("shelf", "Shelf", "actions = [\"play\"]"),
        variant("slow", "Slow", "actions = [\"tour\"]"),
        variant("fast", "Fast", "actions = [\"tour\"]"),
    ];
    let release = publish_parts(&machine, &parts, None);
    let (_desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert!(!screen.disabled("primary") && screen.disabled("action-tour"));
    screen.click(("variant", 1usize));
    assert!(screen.disabled("action-tour"), "that was for Play");
    screen.click(("variant-tour", 1usize));
    screen.click("action-tour");
    assert_eq!(screen.asked(), [play(&release, "tour", Some("fast"))]);
    screen.click("primary");
    assert_eq!(screen.asked(), [play(&release, "play", Some("shelf"))]);
}

#[gpui_kit::test]
fn a_running_release_has_stop_and_no_play(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    let (mut desk, _) = open_data(&machine, 1);
    desk.play(&release, "wait", None);
    let data = desk.until("running", |d| d.all_runs().iter().any(|r| r.is_running()));
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert!(!screen.has("primary") && !screen.has("note-area"));
    assert!(screen.has("running"));
    screen.click("stop");
    let run = data.all_runs()[0].id.clone();
    assert_eq!(screen.asked(), [Intent::Stop(run.clone())]);
    desk.engine.stop_all();
    let data = desk.until("stopped", |d| d.run(&run).is_some_and(|r| !r.is_running()));
    screen.show(&data);
    assert_eq!(screen.label("card"), "Stopped");
    assert_eq!(screen.label("primary"), "Play");
}

#[gpui_kit::test]
fn a_refused_release_cannot_be_started(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    machine.tamper(&release);
    let (_desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert_eq!(screen.label("title"), "Refused release");
    assert!(screen.label("trouble").contains("signature"));
    for id in ["primary", "more", "action-fail", "variants"] {
        assert!(!screen.has(id), "{id}");
    }
    screen.with(|window, cx| {
        window.press("enter", cx);
        window.press("space", cx);
    });
    assert_eq!(screen.asked(), []);
    screen.view(|view, window, cx| view.go(Section::Storage, window, cx));
    assert_eq!(screen.asked(), []);
}

#[gpui_kit::test]
fn what_another_process_does_appears(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let first = machine.publish("Softer shadows");
    let (mut desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    machine.publish("Painted garden");
    let data = desk.until("the second", |d| d.releases().len() == 2);
    screen.show(&data);
    // Newest first, below the name of the app, and the selection stays.
    assert_eq!(screen.label(("release", 1usize)), "Painted garden");
    assert_eq!(screen.label(("release", 2usize)), "Softer shadows");
    assert_eq!(screen.selected(), Some(first.clone()));
    machine.store.remove(&first).unwrap();
    let data = desk.until("removed", |d| d.releases().len() == 1);
    screen.show(&data);
    assert_eq!(screen.label("title"), "Painted garden");
}

#[gpui_kit::test]
fn removing_and_cleaning_ask_first(cx: &mut TestAppContext) {
    let machine = Machine::new();
    std::fs::write(
        machine.root().join("policy.toml"),
        "keep_newest = 0\nkeep_days = 0",
    )
    .unwrap();
    let release = machine.publish("Painted garden");
    let (_desk, data) = open_data(&machine, 1);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    screen.view(|view, window, cx| view.go(Section::Storage, window, cx));
    screen.click(("remove", 0usize));
    assert_eq!(screen.asked(), []);
    screen.with(|window, cx| window.press("escape", cx));
    assert_eq!(screen.asked(), []);
    screen.click(("remove", 0usize));
    screen.with(|window, cx| window.click("ok", cx));
    assert_eq!(screen.asked(), [Intent::Remove(Where::Here, release)]);
    screen.click("clean");
    assert_eq!(screen.asked(), []);
    screen.click("ok");
    assert_eq!(screen.asked(), [Intent::Clean(Where::Here)]);
}

#[gpui_kit::test]
fn a_link_selects_and_starts_nothing(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let old = machine.publish("Softer shadows");
    machine.publish("Painted garden");
    let (_desk, data) = open_data(&machine, 2);
    let key = machine.store.public_key().unwrap().id();
    let link = |key: &str, release: &str| -> Link {
        format!("rampe://release?key={key}&app=court&release={release}")
            .parse()
            .unwrap()
    };
    let mut screen = Screen::open(cx);
    // It waits for the releases when it was what started the window.
    let first = link(&key, old.release.as_str());
    screen.view(|view, window, cx| view.open(first, window, cx));
    screen.show(&data);
    assert_eq!(screen.selected(), Some(old.clone()));

    let new = data.releases()[0].id.clone();
    screen.view(|view, window, cx| view.go(Section::Runs, window, cx));
    // The same id signed by somebody else is not the same release.
    let wrong = link(&"0".repeat(32), new.release.as_str());
    screen.view(|view, window, cx| view.open(wrong, window, cx));
    assert_eq!(
        (screen.selected(), screen.section()),
        (Some(old), Section::Runs)
    );
    let right = link(&key, new.release.as_str());
    screen.view(|view, window, cx| view.open(right, window, cx));
    assert_eq!(
        (screen.selected(), screen.section()),
        (Some(new), Section::Releases)
    );
    assert_eq!(screen.asked(), []);
}

#[gpui_kit::test]
fn a_link_to_a_new_release_waits_for_its_server(cx: &mut TestAppContext) {
    let (here, lab) = (Machine::new(), Machine::new());
    let linked = lab.serve("lab");
    let release = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&linked).unwrap();
    let link: Link = Link::Release {
        key: linked.keys[0].id(),
        app: release.app.clone(),
        release: release.release.clone(),
    };
    let mut screen = Screen::open(cx);
    // As it is right after the start, before the server was asked.
    let early = Snapshot {
        library: Library::Open(Vec::new()),
        servers: vec![Server {
            name: id("lab"),
            url: linked.url.to_string(),
            keys: vec![linked.keys[0].id()],
            answer: None,
        }],
        ..Snapshot::default()
    };
    screen.show(&early);
    screen.view(|view, window, cx| view.open(link, window, cx));
    assert_eq!(screen.selected(), None);
    let mut desk = Desk::at(here.root());
    let data = desk.until("synced", |d| state(d, &release).is_some());
    screen.show(&data);
    assert_eq!(screen.selected(), Some(release));
}

#[gpui_kit::test]
fn a_server_is_trusted_only_after_a_click(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let (_desk, mut data) = open_data(&machine, 0);
    let key = machine.store.public_key().unwrap();
    let link: Link = format!("rampe://source?url=https://lab.example.com&key={key}&name=lab")
        .parse()
        .unwrap();
    let mut screen = Screen::open(cx);
    screen.show(&data);
    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    assert_eq!(screen.label("fingerprint"), key.id());
    // The window came up by itself. Somebody who was typing must not agree by accident.
    screen.with(|window, cx| window.press("enter", cx));
    assert_eq!(screen.asked(), []);
    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    screen.click("cancel");
    assert_eq!(screen.asked(), []);

    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    screen.click("trust");
    let asked = screen.asked();
    let [Intent::AddServer(linked)] = &asked[..] else {
        panic!("{asked:?}")
    };
    assert_eq!(
        (linked.name.as_str(), &linked.keys[..]),
        ("lab", &[key.clone()][..])
    );

    // The name belongs to another server already, so this one can't pass for it.
    data.servers = vec![Server {
        name: id("lab"),
        url: "https://other.example.com".into(),
        keys: vec!["0".repeat(32)],
        answer: None,
    }];
    screen.show(&data);
    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    screen.click("trust");
    let asked = screen.asked();
    assert!(matches!(&asked[..], [Intent::AddServer(l)] if l.name == id("lab-2")));

    // One that is known is not asked about again.
    data.servers[0].url = "https://lab.example.com".into();
    data.servers[0].keys = vec![key.id()];
    screen.show(&data);
    screen.view(|view, window, cx| view.open(link, window, cx));
    assert!(!screen.has("trust"));
}

#[gpui_kit::test]
fn a_release_on_a_server_is_downloaded_first(cx: &mut TestAppContext) {
    let (here, lab) = (Machine::new(), Machine::new());
    let release = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&lab.serve("lab")).unwrap();
    let mut desk = Desk::at(here.root());
    let mut data = desk.until("synced", |d| state(d, &release).is_some());
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert_eq!(screen.label(("server", 0usize)), "lab connected");
    assert_eq!(screen.label("primary"), "Download");
    assert!(!screen.has("variants") && !screen.has("action-fail"));
    screen.click("primary");
    assert_eq!(screen.asked(), [Intent::Download(release.clone())]);

    let Library::Open(releases) = &mut data.library else {
        unreachable!()
    };
    releases[0].state = State::Downloading {
        have: 40,
        size: 100,
        stopping: false,
    };
    screen.show(&data);
    let percent = screen.with(|window, _| window.find("progress").numeric_value());
    assert_eq!(percent, Some(40.));
    assert!(!screen.has("primary"));
    screen.click("stop-download");
    assert_eq!(screen.asked(), [Intent::StopDownload(release.clone())]);

    desk.engine.send(Intent::Download(release.clone()));
    let data = desk.until("ready", |d| state(d, &release) == Some(State::Ready));
    screen.show(&data);
    assert_eq!(screen.label("primary"), "Play");
}

#[gpui_kit::test]
fn a_report_that_was_not_sent_can_be_sent_again(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    let (mut desk, _) = open_data(&machine, 1);
    desk.play(&release, "play", None);
    let ended = |d: &Snapshot| d.all_runs().iter().any(|r| !r.is_running());
    let mut data = desk.until("ended", ended);
    let run = data.all_runs()[0].id.clone();
    let mut screen = Screen::open(cx);
    let mut show = |screen: &mut Screen, sending| {
        data.runs.as_mut().unwrap()[0].sending = Some(sending);
        screen.show(&data);
    };
    show(
        &mut screen,
        Sending::Failed {
            reason: "lab doesn't answer".into(),
            again: true,
        },
    );
    screen.view(|view, window, cx| view.show_run(run.clone(), window, cx));
    assert_eq!(screen.label("trouble"), "Lab doesn't answer.");
    screen.click("send");
    assert_eq!(screen.asked(), [Intent::Send(run.clone())]);

    // The report is there, the note isn't.
    let data = {
        let first = &mut data.runs.as_mut().unwrap()[0];
        first.note = "Too dark.".into();
        first.sending = Some(Sending::Sent);
        first.note_sending = Some(Sending::Failed {
            reason: "the Rampe there is older".into(),
            again: false,
        });
        data
    };
    screen.show(&data);
    assert_eq!(screen.label("trouble"), "The Rampe there is older.");
    assert!(screen.label("note-state").contains("doesn't have it"));
    screen.click("send");
    assert_eq!(screen.asked(), [Intent::Send(run)]);
}

#[gpui_kit::test]
fn a_run_that_ends_comes_to_the_front_and_asks_for_a_note(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let first = machine.publish("Softer shadows");
    let second = machine.publish("Painted garden");
    let (mut desk, data) = open_data(&machine, 2);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    let mut play = |release: &ReleaseRef| {
        let before = machine.store.runs().unwrap().len();
        desk.play(release, "play", None);
        desk.until("ended", |d| {
            d.all_runs().len() > before && !d.all_runs()[0].is_running()
        })
    };
    // Somebody looked at something else meanwhile.
    screen.view(|view, window, cx| view.go(Section::Storage, window, cx));
    screen.asked();
    let data = play(&first);
    let run = data.all_runs()[0].id.clone();
    screen.show(&data);
    assert_eq!(screen.section(), Section::Releases);
    assert_eq!(screen.selected().as_ref(), Some(&first));
    // No click is needed to write.
    screen.type_text("Slower");
    assert_eq!(screen.asked(), []);
    // The same data again takes nothing away from somebody who has moved on.
    screen.view(|view, window, cx| view.go(Section::Storage, window, cx));
    screen.show(&data);
    assert_eq!(screen.section(), Section::Storage);

    // Whoever is writing goes on writing.
    screen.view(|view, window, cx| view.show_release(first.clone(), window, cx));
    screen.click("note-area");
    screen.type_text(", please");
    let data = play(&second);
    screen.show(&data);
    assert_eq!(screen.selected().as_ref(), Some(&first));
    screen.type_text(".");

    // A note that nobody goes on with is saved by itself.
    assert_eq!(screen.asked(), []);
    screen.cx.executor().advance_clock(Duration::from_secs(30));
    screen.cx.run_until_parked();
    assert_eq!(screen.asked(), []);
    screen.cx.executor().advance_clock(Duration::from_secs(31));
    screen.cx.run_until_parked();
    let asked = screen.asked();
    let [Intent::SaveNote(of, text)] = &asked[..] else {
        panic!("{asked:?}")
    };
    // Coming back by a click puts the cursor where it was clicked.
    assert_eq!((of, text.len()), (&run, "Slower, please.".len()));
}

#[gpui_kit::test]
fn keys_and_typing_move_through_the_list(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let releases: Vec<_> = ["One", "Two", "Three"].map(|t| machine.publish(t)).into();
    let (_desk, data) = open_data(&machine, 3);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    screen.click(("release", 1usize));
    screen.with(|window, cx| window.press("down", cx));
    assert_eq!(screen.selected().as_ref(), Some(&releases[1]));
    screen.with(|window, cx| window.press("up", cx));
    assert_eq!(screen.selected().as_ref(), Some(&releases[2]));
    screen.click("search");
    screen.type_text("tw");
    assert_eq!(screen.label(("release", 1usize)), "Two");
    assert!(!screen.has(("release", 2usize)));
}

#[gpui_kit::test]
fn an_empty_or_broken_store_says_what_to_do(cx: &mut TestAppContext) {
    let mut screen = Screen::open(cx);
    let library = |library| Snapshot {
        library,
        ..Snapshot::default()
    };
    for (data, expected) in [
        (Library::Missing("/tmp/none".into()), "Nothing here yet"),
        (Library::Open(Vec::new()), "No releases yet"),
        (
            Library::Broken {
                store: "/tmp/bad".into(),
                reason: "It is damaged.".into(),
            },
            "The store can't be read",
        ),
    ] {
        screen.show(&library(data));
        assert_eq!(screen.label("empty"), expected);
    }
}

#[gpui_kit::test]
fn both_themes_are_ours(cx: &mut TestAppContext) {
    let screen = Screen::open(cx);
    screen.cx.update(|cx| {
        let light = cx.theme().background;
        assert_eq!(cx.theme().theme_name().as_ref(), "Rampe Light");
        Theme::change(ThemeMode::Dark, None, cx);
        assert_eq!(cx.theme().theme_name().as_ref(), "Rampe Dark");
        assert!(cx.theme().background.l < 0.2 && light.l > 0.9);
    });
}
