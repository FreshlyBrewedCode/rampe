//! Repositories on GitHub: a link to one, the row in Settings, its token, and where the page of
//! releases says that somebody has to do something.

use common::github::has_secret;
use common::{Apps, patiently};
use gpui_kit::ClipboardItem;
use gpui_kit::test::TestQueryExt;
use jiff::Timestamp;
use rampe_core::TokenTrouble;
use rampe_core::linked::Preparation;
use rampe_core::repositories::LinkedRepository;
use rampe_ui::repository::{Repository, Standing};

use super::*;

const TOKEN: &str = "github_pat_TEST_b51c7e0d";

/// A window that shows Settings of a computer with the repository `apps`.
struct Page<'a> {
    screen: Screen<'a>,
    desk: Desk,
    data: Snapshot,
    here: Machine,
    apps: Apps,
}

impl<'a> Page<'a> {
    fn open(cx: &'a mut TestAppContext) -> Self {
        Self::of(cx, Apps::new())
    }

    fn of(cx: &'a mut TestAppContext, apps: Apps) -> Self {
        let here = Machine::new();
        here.store.add_repository(&apps.linked("apps")).unwrap();
        let mut desk = Desk::with(here.root(), patiently());
        let data = desk.until("asked", |d| {
            let apps = d.repository(&id("apps"));
            apps.is_some_and(|apps| apps.standing != Standing::Asking)
                && d.storage.iter().all(|place| place.kept.is_some())
        });
        let mut screen = Screen::open_tall(cx, 2400.);
        screen.with(|window, _| window.activate_window());
        screen.show(&data);
        screen.view(|view, window, cx| view.go(Section::Settings, window, cx));
        Page {
            screen,
            desk,
            data,
            here,
            apps,
        }
    }

    /// Lets the engine do what was asked for, and shows what comes of it.
    #[track_caller]
    fn pass_on(&mut self, what: &str, fits: impl Fn(&Snapshot) -> bool) -> Vec<Intent> {
        let asked = self.screen.asked();
        assert!(!asked.is_empty(), "{what}: nothing was asked for");
        for intent in asked.clone() {
            self.desk.engine.send(intent);
        }
        self.wait(what, fits);
        asked
    }

    #[track_caller]
    fn wait(&mut self, what: &str, fits: impl Fn(&Snapshot) -> bool) {
        self.data = self.desk.until(what, fits);
        self.screen.show(&self.data);
    }

    fn press(&mut self, key: &str) {
        self.screen.with(|window, cx| window.press(key, cx));
    }

    /// Puts it into the field as most people will.
    fn paste(&mut self, text: &str) {
        let text = text.to_owned();
        self.screen.with(|window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            window.press(&shortcut("v"), cx);
        });
    }

    fn clipboard(&mut self) -> Option<String> {
        self.screen
            .with(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
    }

    /// Everything that a test or a screen reader finds in the window.
    fn everything(&mut self) -> String {
        self.screen
            .with(|window, _| format!("{:?}", window.elements()))
    }
}

fn link(repository: &str, key: &rampe_core::keys::PublicKey) -> Link {
    format!("rampe://source?repository={repository}&key={key}&name=apps")
        .parse()
        .unwrap()
}

/// The repository as the window hears of it, without anybody having asked it.
fn known(linked: LinkedRepository, standing: Standing) -> Repository {
    Repository {
        name: linked.name.clone(),
        linked: Some(linked),
        standing,
        looking: false,
        answered: None,
        token: None,
        advice: None,
    }
}

#[gpui_kit::test]
fn a_repository_is_trusted_only_after_a_click(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let (_desk, mut data) = open_data(&machine, 0);
    let key = machine.store.public_key().unwrap();
    let to_apps = link("owner/apps", &key);
    let mut screen = Screen::open(cx);
    screen.show(&data);
    screen.view(|view, window, cx| view.open(to_apps.clone(), window, cx));
    assert_eq!(screen.label("fingerprint"), key.id());
    assert!(!screen.has("offer-note"));
    let agree = shortcut("enter");
    for key in ["enter", "enter", &agree, "space"] {
        screen.with(|window, cx| window.press(key, cx));
        assert_eq!(screen.asked(), [], "nobody agreed");
    }
    screen.view(|view, window, cx| view.open(to_apps.clone(), window, cx));
    screen.click("cancel");
    assert_eq!(screen.asked(), []);
    screen.view(|view, window, cx| view.open(to_apps.clone(), window, cx));
    screen.click("trust");
    let repository = "owner/apps".parse().unwrap();
    let linked = LinkedRepository::new(id("apps"), repository, vec![key.clone()]);
    let add = |linked: &LinkedRepository| Intent::AddRepository(Box::new(linked.clone()));
    assert_eq!(screen.asked(), [add(&linked)]);

    // The same one isn't asked about again.
    data.repositories = vec![known(linked.clone(), Standing::Asking)];
    screen.show(&data);
    screen.view(|view, window, cx| view.open(to_apps, window, cx));
    assert!(!screen.has("trust"));
    assert_eq!((screen.notices(), screen.asked()), (1, vec![]));

    // With another key it is another source, and says so. It can't take the place of the first.
    let other = Machine::new().store.public_key().unwrap();
    screen.view(|view, window, cx| view.open(link("owner/apps", &other), window, cx));
    assert_eq!(screen.label("fingerprint"), other.id());
    let note = screen.label("offer-note");
    assert!(note.contains("which is taken on this computer"), "{note}");
    assert!(note.contains("with another key"), "{note}");
    screen.click("trust");
    let another = LinkedRepository {
        name: id("apps-2"),
        keys: vec![other],
        ..linked.clone()
    };
    assert_eq!(screen.asked(), [add(&another)]);

    // Another repository with the same key is only another name.
    screen.view(|view, window, cx| view.open(link("owner/games", &key), window, cx));
    let note = screen.label("offer-note");
    assert!(!note.contains("another key"), "{note}");
    screen.click("cancel");

    // While a build server has its name, it counts for nothing. Adding it again would help nobody.
    data.repositories[0].standing = Standing::NameTaken;
    screen.show(&data);
    screen.view(|view, window, cx| view.open(link("owner/apps", &key), window, cx));
    assert!(!screen.has("trust"));
}

#[gpui_kit::test]
fn a_pasted_link_to_a_repository_is_refused_like_any_other(cx: &mut TestAppContext) {
    let key = Machine::new().store.public_key().unwrap();
    let mut page = Page::open(cx);
    let good = format!("rampe://source?repository=owner/tools&key={key}&name=tools");
    let bad = [
        (
            format!("{good}&url=https://lab.example.com"),
            "only mean one",
        ),
        (good.replace(&format!("&key={key}"), ""), "key"),
        (format!("{good}&token=x"), "token"),
        (good.replace("owner/tools", "owner"), "owner"),
        (good.replace("owner/tools", "../../tools"), "tools"),
        (
            good.replace("owner/tools", "x:SECRET@example.com/o/r"),
            "login",
        ),
        (good.replace("name=tools", "name=My+tools"), "My+tools"),
    ];
    let screen = &mut page.screen;
    for (link, about) in bad {
        screen.click("link");
        screen.with(|window, cx| window.press(&shortcut("a"), cx));
        screen.type_text(&link);
        screen.with(|window, cx| window.press("enter", cx));
        let problem = screen.label("link-problem");
        assert!(problem.contains(about), "{link}: {problem}");
        assert!(!problem.contains("SECRET"), "{problem}");
        assert!(!screen.has("trust"), "{link}");
        assert_eq!(screen.asked(), [], "{link}");
    }
    screen.with(|window, cx| window.press(&shortcut("a"), cx));
    screen.type_text(&good);
    screen.with(|window, cx| window.press("enter", cx));
    assert_eq!(screen.label("fingerprint"), key.id());
    screen.click("trust");
    // Not passed on: that would be the real GitHub.
    assert!(matches!(&screen.asked()[..], [Intent::AddRepository(l)] if l.name == id("tools")));
    assert!(screen.disabled("add"), "the field is empty again");
}

#[gpui_kit::test]
fn a_token_is_pasted_and_never_shown(cx: &mut TestAppContext) {
    let apps = Apps::new();
    let release = apps.give("Painted garden");
    apps.github.hide(TOKEN);
    let mut page = Page::of(cx, apps);
    let missing = page.screen.label("repository-apps");
    assert!(missing.contains("needs a token"), "{missing}");
    assert!(page.screen.label("token-state-apps").starts_with("None."));
    assert!(!page.screen.has("remove-token-apps"));

    page.screen.click("set-token-apps");
    assert!(page.screen.disabled("save-token"));
    page.paste(TOKEN);
    assert!(!page.screen.has("token-warning") && !page.screen.has("token-problem"));
    // Neither what is on the screen nor a copy of it has it.
    let everything = page.everything();
    assert!(everything.contains("save-token"), "{everything}");
    assert!(!has_secret(everything.as_bytes(), TOKEN), "{everything}");
    page.screen
        .with(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("before".into())));
    for key in ["a", "c", "x"] {
        page.press(&shortcut(key));
        assert_eq!(page.clipboard().as_deref(), Some("before"), "{key}");
    }
    assert!(!page.screen.disabled("save-token"), "nothing was cut");
    assert_eq!(page.screen.asked(), []);

    page.press("enter");
    assert!(!page.screen.has("token"), "the field is gone");
    let asked = page.pass_on("the release", |d| state(d, &release).is_some());
    assert!(matches!(&asked[..], [Intent::SetToken(l, _)] if l.name == id("apps")));
    assert!(!has_secret(format!("{asked:?}").as_bytes(), TOKEN));
    assert!(page.apps.github.check_token(TOKEN) > 0);
    page.wait("answered", |d| {
        let apps = d.repository(&id("apps")).unwrap();
        apps.standing == Standing::Answered(None) && apps.token.is_some()
    });
    let state = page.screen.label("token-state-apps");
    assert!(state.starts_with("Set less than a minute ago."), "{state}");
    let everything = page.everything();
    assert!(!has_secret(everything.as_bytes(), TOKEN));

    // The next field starts empty, and nothing brings the old text back.
    page.screen.click("set-token-apps");
    for key in ["z", "shift-z", "y"] {
        page.press(&shortcut(key));
        assert!(page.screen.disabled("save-token"), "{key}");
    }
    page.screen.click("cancel-token");

    page.screen.click("remove-token-apps");
    page.screen.click("cancel");
    assert_eq!(page.screen.asked(), []);
    page.screen.click("remove-token-apps");
    page.screen.click("ok");
    let asked = page.pass_on("without", |d| {
        d.repository(&id("apps")).unwrap().token.is_none()
    });
    assert_eq!(asked, [Intent::RemoveToken(id("apps"))]);
    assert!(!page.here.root().join("tokens/apps").exists());
}

#[gpui_kit::test]
fn what_is_no_token_is_refused_in_the_field(cx: &mut TestAppContext) {
    let mut page = Page::open(cx);
    page.screen.click("set-token-apps");
    let long = "x".repeat(5000);
    // Several lines become spaces in such a field, and a tab would go without a word.
    for bad in [
        "SECRET two",
        "SECRET\ntwo",
        "SECRET\r\n\r\ntwo",
        "SECRET\ttwo",
        "SECR\u{e9}T",
        &long,
    ] {
        page.paste(bad);
        let problem = page.screen.label("token-problem");
        assert!(
            problem.starts_with("That is no token"),
            "{bad:?}: {problem}"
        );
        assert!(!problem.contains("SECR"), "{problem}");
        assert!(
            page.screen.disabled("save-token"),
            "{bad:?} is in the field"
        );
        page.press("enter");
        assert_eq!(page.screen.asked(), [], "{bad:?}");
    }
    // Typed by hand it is refused when somebody wants to set it.
    page.screen.type_text("SECRET two");
    assert!(
        !page.screen.has("token-problem"),
        "it is about the old text"
    );
    page.screen.click("save-token");
    assert!(page.screen.label("token-problem").contains("a space in it"));
    assert_eq!(page.screen.asked(), []);

    // What can do more than it has to gets a warning, and can be set all the same.
    page.press(&shortcut("a"));
    page.paste(" ghp_TEST\n");
    let warning = page.screen.label("token-warning");
    assert!(warning.contains("classic token"), "{warning}");
    page.screen.click("save-token");
    let asked = page.screen.asked();
    assert!(matches!(&asked[..], [Intent::SetToken(..)]), "{asked:?}");
}

/// It is there only while somebody gives a token to exactly this repository.
#[gpui_kit::test]
fn the_field_goes_with_what_it_is_for(cx: &mut TestAppContext) {
    let mut page = Page::open(cx);
    let good = page.data.clone();
    let mut renamed = good.clone();
    let repository = &mut renamed.repositories[0];
    repository.name = id("games");
    if let Some(linked) = &mut repository.linked {
        linked.name = id("games");
    }
    let mut taken = good.clone();
    taken.repositories[0].standing = Standing::NameTaken;
    let mut gone = good.clone();
    gone.repositories.clear();
    let mut other = good.clone();
    if let Some(linked) = &mut other.repositories[0].linked {
        linked.keys = vec![Machine::new().store.public_key().unwrap()];
    }
    for data in [&renamed, &taken, &gone, &other] {
        page.screen.show(&good);
        page.screen.click("set-token-apps");
        page.paste(TOKEN);
        page.screen.show(&good);
        assert!(page.screen.has("token"), "new data takes nothing away");
        page.screen.show(data);
        assert!(!page.screen.has("token"));
        page.press("enter");
        assert_eq!(page.screen.asked(), []);
    }
    page.screen.show(&good);
    page.screen.click("set-token-apps");
    page.paste(TOKEN);
    page.press(&shortcut("1"));
    assert_eq!(page.screen.section(), Section::Releases);
    page.press(&shortcut("4"));
    assert!(!page.screen.has("token"), "whoever leaves is done with it");
    assert_eq!(page.screen.unsaved(), []);
}

#[gpui_kit::test]
fn a_repository_is_used_like_a_build_server(cx: &mut TestAppContext) {
    let apps = Apps::new();
    let old = apps.give("Painted garden");
    let mut page = Page::of(cx, apps);
    page.wait("the release", |d| state(d, &old).is_some());
    assert_eq!(page.screen.selected().as_ref(), Some(&old));
    let status = page.screen.label("repository-apps");
    assert!(status.starts_with("GitHub last answered less"), "{status}");
    assert!(!page.screen.has("reports-apps"));

    page.screen.click(("prepare-court-apps", 1usize));
    page.pass_on("prepared", |d| {
        d.followed()[0].1.of(&id("court")) == Preparation::Newest
    });
    page.screen.click(("prepare-new-apps", 2usize));
    page.pass_on("later ones", |d| {
        d.followed()[0].1.new_apps == Preparation::All
    });
    page.screen.click("building-apps");
    assert_eq!(page.screen.asked(), [], "it asks first");
    page.screen.click("allow");
    let source = |d: &Snapshot| d.source(&id("apps")).unwrap().building;
    page.pass_on("allowed", source);

    let new = page.apps.give("Second try");
    page.screen.click("look-now-apps");
    let asked = page.pass_on("the new one", |d| state(d, &new).is_some());
    assert_eq!(asked, [Intent::LookNow(id("apps"))]);

    page.screen.click("rename-apps");
    page.press(&shortcut("a"));
    page.screen.type_text("games");
    page.press("enter");
    let asked = page.pass_on("renamed", |d| state(d, &there("games", &new)).is_some());
    assert_eq!(asked, [Intent::RenameRepository(id("apps"), id("games"))]);
    assert_eq!(page.screen.selected(), Some(there("games", &old)));
    // All that was decided about it goes along.
    let data = &page.data;
    assert!(data.source(&id("games")).unwrap().building);
    assert_eq!(data.followed()[0].1.new_apps, Preparation::All);

    page.screen.click("forget-games");
    page.screen.click("cancel");
    assert_eq!(page.screen.asked(), []);
    page.screen.click("forget-games");
    page.screen.click("ok");
    let asked = page.pass_on("gone", |d| {
        d.repositories.is_empty() && d.releases().is_empty()
    });
    assert_eq!(asked, [Intent::ForgetRepository(id("games"))]);
    assert!(!page.screen.has("forget-games") && !page.screen.has("building-games"));
}

#[gpui_kit::test]
fn a_name_belongs_to_one_source(cx: &mut TestAppContext) {
    let mut page = Page::open(cx);
    page.here
        .store
        .add_source(&Machine::new().serve("lab"))
        .unwrap();
    page.wait("both", |d| d.servers.len() == 1);
    for (from, to, about) in [
        ("rename-apps", "lab", "a build server lab"),
        ("rename-lab", "apps", "a repository apps"),
    ] {
        page.screen.click(from);
        page.press(&shortcut("a"));
        page.screen.type_text(to);
        page.press("enter");
        let problem = page.screen.label("name-problem");
        assert!(problem.contains(about), "{problem}");
        assert_eq!(page.screen.asked(), []);
        page.screen.click("cancel-name");
    }

    // While a build server has its name, what is pressed is about that.
    let mut data = page.data.clone();
    data.repositories[0].standing = Standing::NameTaken;
    page.screen.show(&data);
    let status = page.screen.label("repository-apps");
    assert!(status.contains("build server another name"), "{status}");
    for button in [
        "rename-apps",
        "forget-apps",
        "look-now-apps",
        "set-token-apps",
    ] {
        assert!(!page.screen.has(button), "{button}");
    }
    // Of one that can't be read nothing is known. It can only go.
    data.repositories[0].linked = None;
    data.repositories[0].standing = Standing::Unreadable("It says nothing.".into());
    page.screen.show(&data);
    for button in ["rename-apps", "look-now-apps", "set-token-apps"] {
        assert!(!page.screen.has(button), "{button}");
    }
    page.screen.click("forget-apps");
    page.screen.click("ok");
    assert_eq!(page.screen.asked(), [Intent::ForgetRepository(id("apps"))]);
}

/// Whoever looks at the releases finds the way to where something has to be done.
#[gpui_kit::test]
fn a_token_that_is_needed_leads_to_settings(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let (_desk, mut data) = open_data(&machine, 0);
    let linked = Apps::new().linked("apps");
    let mut screen = Screen::open(cx);
    data.repositories = vec![known(linked, Standing::Token(TokenTrouble::Missing))];
    screen.show(&data);
    assert_eq!(screen.section(), Section::Releases);
    screen.click("to-settings");
    assert_eq!(screen.section(), Section::Settings);

    let machine = Machine::new();
    machine.publish("Mine");
    let (_desk, more) = open_data(&machine, 1);
    data.library = more.library;
    for (standing, word, leads) in [
        (
            Standing::Token(TokenTrouble::Missing),
            "needs a token",
            true,
        ),
        (Standing::Token(TokenTrouble::Refused), "not accepted", true),
        (Standing::Rests(Timestamp::now()), "rests until", false),
        (Standing::Failed("No.".into()), "not reachable", false),
        (Standing::Answered(None), "up to date", false),
    ] {
        data.repositories[0].standing = standing;
        screen.show(&data);
        screen.view(|view, window, cx| view.go(Section::Releases, window, cx));
        assert!(screen.label(("repository", 0usize)).contains(word));
        screen.click(("repository", 0usize));
        assert_eq!(screen.section() == Section::Settings, leads, "{word}");
    }

    // Before the time that GitHub named a press would do nothing, so there is none.
    screen.view(|view, window, cx| view.go(Section::Settings, window, cx));
    assert!(!screen.disabled("look-now-apps"));
    data.repositories[0].standing = Standing::Rests(Timestamp::now());
    screen.show(&data);
    assert!(screen.disabled("look-now-apps"));
}

/// A release link says only the key, and several sources can have the same one.
#[gpui_kit::test]
fn a_release_link_finds_a_repository(cx: &mut TestAppContext) {
    let apps = Apps::new();
    let of_apps = apps.give("Painted garden");
    let on_server = there("lab", &of_apps);
    let key = apps.publisher.store.public_key().unwrap();
    let link = Link::Release {
        key: key.id(),
        app: of_apps.app.clone(),
        release: of_apps.release.clone(),
    };
    let here = Machine::new();
    let linked = apps.linked("apps");
    let mut screen = Screen::open(cx);
    // Right after the start, before anybody was asked. The link waits for that.
    let mut early = Snapshot {
        library: Library::Open(Vec::new()),
        repositories: vec![known(linked.clone(), Standing::Asking)],
        ..Snapshot::default()
    };
    screen.show(&early);
    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    assert_eq!((screen.selected(), screen.notices()), (None, 0));
    here.store.add_repository(&linked).unwrap();
    let mut desk = Desk::with(here.root(), patiently());
    let data = desk.until("synced", |d| state(d, &of_apps).is_some());
    screen.show(&data);
    assert_eq!(screen.selected().as_ref(), Some(&of_apps));

    // The same release from a build server too: that is the one that is meant.
    here.store.add_source(&apps.publisher.serve("lab")).unwrap();
    let data = desk.until("both", |d| state(d, &on_server).is_some());
    screen.show(&data);
    screen.view(|view, window, cx| view.open(link.clone(), window, cx));
    assert_eq!(screen.selected(), Some(on_server));

    // It rests, and says that it isn't there instead of waiting for ever.
    early.repositories[0].standing = Standing::Rests(Timestamp::now());
    screen.show(&early);
    screen.view(|view, window, cx| view.open(link, window, cx));
    assert_eq!(screen.notices(), 1);
}
