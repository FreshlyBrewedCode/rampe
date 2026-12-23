//! The page for decisions.

use rampe_core::cleanup::{OverLimit, Settings};
use rampe_core::linked::{Linked, Preparation};
use rampe_ui::settings::{PolicyChange, Saving};

use super::*;

/// The page, what it shows, and the engine that does what it asks for.
struct Page<'a> {
    screen: Screen<'a>,
    desk: Desk,
    data: Snapshot,
}

impl<'a> Page<'a> {
    fn open(cx: &'a mut TestAppContext, here: &Machine, fits: impl Fn(&Snapshot) -> bool) -> Self {
        let mut desk = Desk::at(here.root());
        desk.engine.send(Intent::Measure);
        let data = desk.until("the page", |d| {
            d.storage.len() == d.servers.len() + 1
                && d.storage.iter().all(|p| p.kept.is_some())
                && fits(d)
        });
        let mut screen = Screen::open_tall(cx, 2400.);
        screen.with(|window, _| window.activate_window());
        screen.show(&data);
        screen.view(|view, window, cx| view.go(Section::Settings, window, cx));
        Page { screen, desk, data }
    }

    /// Lets the engine do what was asked for, and shows what comes of it.
    #[track_caller]
    fn pass_on(&mut self, what: &str, fits: impl Fn(&Snapshot) -> bool) -> Vec<Intent> {
        let asked = self.screen.asked();
        assert!(!asked.is_empty(), "{what}: nothing was asked for");
        for intent in asked.clone() {
            self.desk.engine.send(intent);
        }
        self.data = self.desk.until(what, fits);
        self.screen.show(&self.data);
        asked
    }

    fn retype(&mut self, field: &'static str, text: &str) {
        self.screen.with(|window, cx| {
            window.click(field, cx);
            window.press(&shortcut("a"), cx);
            window.press("backspace", cx);
            window.input(text, cx);
        });
    }

    fn press(&mut self, key: &str) {
        self.screen.with(|window, cx| window.press(key, cx));
    }
}

fn settings(data: &Snapshot, at: usize) -> Option<Settings> {
    let kept = data.storage.get(at)?.kept.as_ref()?.as_ref().ok()?;
    Some(kept.settings)
}

/// A computer that trusts `lab`, which has these releases.
fn trusting(lab: Linked) -> Machine {
    let here = Machine::new();
    here.store.add_source(&lab).unwrap();
    here
}

#[gpui_kit::test]
fn a_pasted_link_is_asked_about_like_any_other(cx: &mut TestAppContext) {
    let here = Machine::new();
    let key = Machine::new().store.public_key().unwrap();
    let mut page = Page::open(cx, &here, |_| true);
    let screen = &mut page.screen;
    assert!(screen.disabled("add"));
    let good = format!("rampe://source?url=https://lab.example.com&key={key}&name=lab");
    let bad = [
        ("hello".to_owned(), "rampe://"),
        ("https://lab.example.com".into(), "rampe://"),
        (
            "rampe://source?url=https://lab.example.com&name=lab".into(),
            "key",
        ),
        (format!("{good}&name=other"), "name"),
        (format!("{good}&trust=yes"), "trust"),
        (good.replace("https", "http"), "https"),
        (
            format!(
                "rampe://release?key={}&app=clock&release=20261222-101500-0a1b2c",
                key.id()
            ),
            "rampe server invite",
        ),
    ];
    for (link, about) in bad {
        screen.click("link");
        screen.with(|window, cx| window.press(&shortcut("a"), cx));
        screen.type_text(&link);
        screen.with(|window, cx| window.press("enter", cx));
        let problem = screen.label("link-problem");
        assert!(problem.contains(about), "{link}: {problem}");
        assert!(!screen.has("trust"), "{link}");
        assert_eq!(screen.asked(), [], "{link}");
    }

    screen.with(|window, cx| window.press(&shortcut("a"), cx));
    screen.type_text(&format!(" {good}\u{20}"));
    assert!(!screen.has("link-problem"), "it is about the old text");
    screen.click("add");
    assert_eq!(screen.label("fingerprint"), key.id());
    assert_eq!(screen.asked(), [], "pasting trusts nobody");
    screen.click("cancel");
    assert_eq!(screen.asked(), []);
    screen.click("add");
    screen.click("trust");
    assert!(matches!(&screen.asked()[..], [Intent::AddServer(l)] if l.name == id("lab")));
    assert!(screen.disabled("add"), "the field is empty again");
}

#[gpui_kit::test]
fn enter_doesnt_agree_to_a_pasted_link(cx: &mut TestAppContext) {
    let here = Machine::new();
    let key = Machine::new().store.public_key().unwrap();
    let mut page = Page::open(cx, &here, |_| true);
    let screen = &mut page.screen;
    screen.click("link");
    screen.type_text(&format!(
        "rampe://source?url=https://lab.example.com&key={key}&name=lab"
    ));
    // Enter opens the question. Whoever holds it down or presses it again hasn't read that.
    screen.with(|window, cx| window.press("enter", cx));
    assert!(screen.has("trust"));
    let agree = shortcut("enter");
    for key in ["enter", "enter", "enter", &agree, "space", "enter"] {
        screen.with(|window, cx| window.press(key, cx));
        assert_eq!(screen.asked(), [], "nobody agreed");
    }
    assert_eq!(here.store.sources().unwrap(), []);
}

#[gpui_kit::test]
fn a_new_computer_gets_its_first_server_here(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let lab = Machine::new();
    let release = there("lab", &lab.publish("Painted garden"));
    let linked = lab.serve("lab");
    let mut desk = Desk::at(dir.path().join("store"));
    let data = desk.until("missing", |d| matches!(d.library, Library::Missing(_)));
    let mut screen = Screen::open(cx);
    screen.show(&data);
    assert!(screen.has("empty"));
    screen.with(|window, cx| window.press(&shortcut(","), cx));
    assert_eq!(screen.section(), Section::Settings);
    assert!(!screen.has("empty") && !screen.has("keep-newest"));
    screen.click("link");
    let (url, key) = (linked.url.as_str(), &linked.keys[0]);
    screen.type_text(&format!("rampe://source?url={url}&key={key}&name=lab"));
    screen.click("add");
    screen.click("trust");
    let asked = screen.asked();
    asked.into_iter().for_each(|i| desk.engine.send(i));
    let data = desk.until("synced", |d| state(d, &release).is_some());
    screen.show(&data);
    assert_eq!(screen.section(), Section::Settings);
    assert!(screen.label("reach-lab").starts_with("Connected."));
}

#[gpui_kit::test]
fn a_build_server_is_renamed_and_used_as_before(cx: &mut TestAppContext) {
    let lab = Machine::new();
    let old = there("lab", &lab.publish("Painted garden"));
    let here = trusting(lab.serve("lab"));
    let other = Machine::new().serve("other");
    here.store.add_source(&other).unwrap();
    let mut page = Page::open(cx, &here, |d| state(d, &old).is_some());
    assert_eq!(page.screen.selected().as_ref(), Some(&old));

    page.screen.click("rename-lab");
    for (name, about) in [
        ("other", "already"),
        ("local", "this computer"),
        ("My lab", "Small letters"),
        ("../lab", "Small letters"),
        ("-", "Small letters"),
        (" ", "Small letters"),
    ] {
        page.retype("name", name);
        page.press("enter");
        let problem = page.screen.label("name-problem");
        assert!(problem.contains(about), "{name}: {problem}");
        assert_eq!(page.screen.asked(), [], "{name}");
    }
    // Its own name is no change, and Cancel is none either.
    page.retype("name", "lab");
    page.press("enter");
    assert!(!page.screen.has("name"));
    page.screen.click("rename-lab");
    page.retype("name", "workshop");
    page.screen.click("cancel-name");
    assert_eq!(page.screen.asked(), []);

    page.screen.click("rename-lab");
    page.retype("name", "workshop");
    page.screen.click("save-name");
    let new = there("workshop", &old);
    let asked = page.pass_on("renamed", |d| {
        state(d, &new).is_some() && d.servers.len() == 2
    });
    assert_eq!(asked, [Intent::RenameServer(id("lab"), id("workshop"))]);
    assert_eq!(page.screen.selected(), Some(new));
    assert!(page.screen.has("rename-workshop") && !page.screen.has("rename-lab"));
    page.desk.until_told("lab is called workshop now");
}

#[gpui_kit::test]
fn a_build_server_is_removed_after_a_question(cx: &mut TestAppContext) {
    let lab = Machine::new();
    let release = there("lab", &lab.publish("Painted garden"));
    let here = trusting(lab.serve("lab"));
    let mut page = Page::open(cx, &here, |d| state(d, &release).is_some());
    here.store.set_pinned(&release, true).unwrap();
    let pinned = |to: bool| {
        let release = release.clone();
        move |d: &Snapshot| d.release(&release).is_some_and(|r| r.pinned == to)
    };
    page.data = page.desk.until("pinned", pinned(true));
    page.screen.show(&page.data);
    page.screen.click("forget-lab");
    assert!(!page.screen.has("ok"), "it says what to do first");

    here.store.set_pinned(&release, false).unwrap();
    page.data = page.desk.until("not pinned", pinned(false));
    page.screen.show(&page.data);
    page.screen.click("forget-lab");
    page.screen.click("cancel");
    assert_eq!(page.screen.asked(), []);
    page.screen.click("forget-lab");
    page.screen.click("ok");
    let asked = page.pass_on("gone", |d| d.servers.is_empty() && d.releases().is_empty());
    assert_eq!(asked, [Intent::ForgetServer(id("lab"))]);
    assert!(!page.screen.has("forget-lab") && !page.screen.has("reports-lab"));
}

#[gpui_kit::test]
fn what_is_sent_and_prepared_is_chosen(cx: &mut TestAppContext) {
    let lab = Machine::new();
    let release = there("lab", &lab.publish("Painted garden"));
    let here = trusting(lab.serve("lab"));
    let mut page = Page::open(cx, &here, |d| state(d, &release).is_some());
    let source = || here.store.source(&id("lab")).unwrap();
    assert!(source().reports);
    page.screen.click("reports-lab");
    page.pass_on("no reports", |d| !d.servers[0].reports);
    assert!(!source().reports);
    // That is no other server, so nobody has to ask it everything again.
    assert_eq!(page.data.servers[0].answer, Some(Ok(())));

    let app = &release.app;
    assert_eq!(source().preparing.of(app), Preparation::Nothing);
    page.screen.click(("prepare-court-lab", 2usize));
    page.pass_on("all", |d| {
        d.servers[0].preparing.of(app) == Preparation::All
    });
    page.screen.click(("prepare-new-lab", 1usize));
    page.pass_on("later ones", |d| {
        d.servers[0].preparing.new_apps == Preparation::Newest
    });
    let preparing = source().preparing;
    assert_eq!(preparing.of(app), Preparation::All);
    assert_eq!(preparing.of(&id("clock")), Preparation::Newest);
    assert!(!source().reports, "the rest is as it was");
}

/// `scripts/prove-macos` presses these keys, because the place on the screen changes too easily.
/// If there is another control in between now, it needs one more there.
#[gpui_kit::test]
fn the_first_app_is_two_steps_from_the_link(cx: &mut TestAppContext) {
    let lab = Machine::new();
    let release = there("lab", &lab.publish("Painted garden"));
    let here = trusting(lab.serve("lab"));
    here.publish("Published here");
    let mut page = Page::open(cx, &here, |d| state(d, &release).is_some());
    page.screen.click("link");
    for key in ["tab", "tab", "right"] {
        page.press(key);
    }
    page.pass_on("the newest", |d| {
        d.servers[0].preparing.of(&release.app) == Preparation::Newest
    });
}

#[gpui_kit::test]
fn the_cleanup_of_this_computer_is_set(cx: &mut TestAppContext) {
    let here = Machine::new();
    here.publish("Softer shadows");
    here.publish("Painted garden");
    let mut page = Page::open(cx, &here, |d| d.releases().len() == 2);
    let policy = here.root().join("policy.toml");

    // An invalid number says what is allowed, and nothing else happens.
    for (field, text) in [
        ("keep-newest", "0"),
        ("keep-newest", ""),
        ("keep-days", "3651"),
        ("max-total", "10,000"),
    ] {
        page.retype(field, text);
        page.press("enter");
        let said = page.screen.label("saving");
        assert!(said.contains("Nothing was changed"), "{text}: {said}");
        assert_eq!(page.screen.asked(), [], "{field} {text}");
        page.screen.view(|view, window, cx| {
            view.go(Section::Runs, window, cx);
            view.go(Section::Settings, window, cx);
        });
        assert!(page.screen.label("saving").starts_with("Pinned releases"));
        page.screen.asked();
    }
    assert!(!policy.exists());

    // Why it doesn't get smaller stands next to the numbers.
    let mut full = page.data.clone();
    if let Some(Ok(kept)) = &mut full.storage[0].kept {
        kept.cleanup.over = Some(OverLimit {
            limit: 30_000_000,
            by: 10_000_000,
            pinned: 24_000_000,
            ..OverLimit::default()
        });
    }
    page.screen.show(&full);
    let said = page.screen.label("dry-run");
    assert!(said.contains("10.0 MB over its limit of 30.0 MB"), "{said}");
    assert!(said.contains("24.0 MB are pinned"), "{said}");
    page.screen.show(&page.data);

    // A valid one is saved when nobody types any more, and the dry run follows it.
    assert_eq!(
        page.screen.label("dry-run"),
        "There is nothing to clean up."
    );
    page.retype("keep-newest", "1");
    assert_eq!(page.screen.asked(), []);
    page.screen.show(&page.data);
    page.screen.type_text("2");
    page.screen.rest();
    let asked = page.screen.asked();
    let change = |change| Intent::ChangePolicy(Where::Here, change);
    assert_eq!(
        asked,
        [change(PolicyChange::KeepNewest(12))],
        "new data took nothing away"
    );
    page.retype("keep-newest", "1");
    page.press("enter");
    page.pass_on("saved", |d| {
        settings(d, 0).is_some_and(|s| s.policy.keep_newest == 1)
            && d.storage[0].saving == Some(Saving::Saved)
    });
    assert_eq!(page.screen.label("saving"), "Saved.");
    page.retype("max-total", "1,5");
    page.press("enter");
    let size = |d: &Snapshot| settings(d, 0).is_some_and(|s| s.policy.max_total_mb == 1500);
    page.pass_on("saved", size);
    let saved = Settings::read(&here.store).unwrap();
    assert_eq!((saved.policy.keep_newest, saved.policy.keep_days), (1, 14));
    assert_eq!(saved.policy.max_total_mb, 1500);

    assert!(!saved.automatic);
    page.screen.click("automatic");
    page.pass_on("automatic", |d| settings(d, 0).is_some_and(|s| s.automatic));
    let saved = Settings::read(&here.store).unwrap();
    assert!(saved.automatic && saved.policy.keep_newest == 1);
}

#[gpui_kit::test]
fn a_number_that_was_just_typed_is_not_lost(cx: &mut TestAppContext) {
    let here = Machine::new();
    let mut page = Page::open(cx, &here, |_| true);
    page.retype("keep-days", "30");
    page.screen
        .view(|view, window, cx| view.go(Section::Releases, window, cx));
    let days = |days| Intent::ChangePolicy(Where::Here, PolicyChange::KeepDays(days));
    assert_eq!(page.screen.asked(), [days(30)]);
    page.screen
        .view(|view, window, cx| view.go(Section::Settings, window, cx));
    page.retype("keep-days", "31");
    page.retype("keep-newest", "nine");
    assert_eq!(
        page.screen.asked(),
        [days(31)],
        "leaving the field is enough"
    );
    page.retype("keep-days", "32");
    assert_eq!(page.screen.unsaved(), [days(32)]);

    let close = app::closer(page.desk.engine.clone(), page.screen.launcher.clone());
    page.screen.with(|window, cx| assert!(close(window, cx)));
    let saved = Settings::read(&here.store).unwrap();
    assert_eq!((saved.policy.keep_days, saved.policy.keep_newest), (32, 5));
}

#[gpui_kit::test]
fn a_run_that_ends_leaves_settings_alone(cx: &mut TestAppContext) {
    let here = Machine::new();
    let release = here.publish("Painted garden");
    let mut page = Page::open(cx, &here, |d| d.releases().len() == 1);
    page.desk.play(&release, "play", None);
    page.retype("keep-days", "3");
    page.screen.rest();
    let ended = |d: &Snapshot| d.all_runs().first().is_some_and(|r| !r.is_running());
    page.data = page.desk.until("ended", ended);
    page.screen.show(&page.data);
    assert_eq!(page.screen.section(), Section::Settings);
    assert!(page.screen.has("later"));
    page.screen.type_text("0");
    let days = PolicyChange::KeepDays(30);
    let typed = Intent::ChangePolicy(Where::Here, days);
    assert_eq!(page.screen.unsaved(), [typed]);
}

#[gpui_kit::test]
fn the_cleanup_of_a_server_is_set_where_it_allows_that(cx: &mut TestAppContext) {
    let (lab, closed) = (Machine::new(), Machine::new());
    let here = trusting(lab.serve_open("lab"));
    here.store.add_source(&closed.serve("closed")).unwrap();
    let mut page = Page::open(cx, &here, |_| true);
    assert!(!page.screen.has("keep-days-closed") && !page.screen.has("automatic-closed"));
    let said = page.screen.label("read-only-closed");
    assert!(
        said.contains("doesn't let launchers change its cleanup"),
        "{said}"
    );

    page.retype("keep-days-lab", "3");
    page.press("enter");
    page.pass_on("saved", |d| {
        settings(d, 2).is_some_and(|s| s.policy.keep_days == 3)
            && d.storage[2].saving == Some(Saving::Saved)
    });
    assert_eq!(page.screen.label("saving-lab"), "Saved.");
    page.screen.click("automatic-lab");
    page.pass_on("automatic", |d| settings(d, 2).is_some_and(|s| s.automatic));
    let there = Settings::read(&lab.store).unwrap();
    assert_eq!((there.policy.keep_days, there.automatic), (3, true));
    for machine in [&here, &closed] {
        assert_eq!(Settings::read(&machine.store).unwrap(), Settings::default());
    }
}

#[gpui_kit::test]
fn what_wasnt_saved_stays_and_can_be_tried_again(cx: &mut TestAppContext) {
    let lab = Machine::new();
    let here = trusting(lab.serve_open("lab"));
    let mut page = Page::open(cx, &here, |_| true);
    let at = Where::Server(id("lab"));
    let good = page.data.clone();
    let with = |change: &dyn Fn(&mut rampe_ui::model::Place)| {
        let mut data = good.clone();
        change(&mut data.storage[1]);
        data
    };
    let reason = "Can't reach lab.".to_owned();
    // It goes away while somebody types.
    page.retype("keep-days-lab", "3");
    let outdated = Some(reason.clone());
    page.screen
        .show(&with(&|place| place.outdated = outdated.clone()));
    let days = Intent::ChangePolicy(at.clone(), PolicyChange::KeepDays(3));
    let unsaved = page.screen.unsaved();
    assert_eq!(unsaved, std::slice::from_ref(&days), "it is still there");
    assert!(page.screen.label("saving-lab").contains("before"));
    page.press("enter");
    page.screen.click("automatic-lab");
    let on = Intent::ChangePolicy(at.clone(), PolicyChange::Automatic(true));
    assert_eq!(page.screen.asked(), [days.clone(), on.clone()]);
    let failed = with(&|place| {
        place.outdated = outdated.clone();
        place.saving = Some(Saving::Failed(reason.clone()));
    });
    for _ in 0..2 {
        page.screen.show(&failed);
        let said = page.screen.label("saving-lab");
        assert_eq!(said, "That wasn't saved. Can't reach lab.");
    }
    page.screen.click("save-again-lab");
    assert_eq!(page.screen.asked(), [days.clone(), on]);
    page.screen
        .show(&with(&|place| place.saving = Some(Saving::Now)));
    assert!(!page.screen.has("save-again-lab"));
    page.screen.show(&failed);
    assert!(page.screen.has("save-again-lab"));
    // Another number takes the place of the one that wasn't saved.
    page.retype("keep-days-lab", "4");
    page.press("enter");
    let four = Intent::ChangePolicy(at.clone(), PolicyChange::KeepDays(4));
    assert_eq!(page.screen.asked(), [four]);
    let saved = with(&|place| {
        place.saving = Some(Saving::Saved);
        if let Some(Ok(kept)) = &mut place.kept {
            kept.settings.policy.keep_days = 4;
            kept.settings.automatic = true;
        }
    });
    page.screen.show(&saved);
    assert_eq!(page.screen.label("saving-lab"), "Saved.");
    assert!(!page.screen.has("save-again-lab"));

    // Whoever has left the page hears it too.
    page.retype("keep-days-lab", "3");
    page.screen
        .view(|view, window, cx| view.go(Section::Runs, window, cx));
    assert!(page.screen.asked().contains(&days));
    page.screen
        .show(&with(&|place| place.saving = Some(Saving::Now)));
    assert_eq!(page.screen.notices(), 0);
    page.screen.show(&failed);
    page.screen.show(&failed);
    assert_eq!(page.screen.notices(), 1);
}
