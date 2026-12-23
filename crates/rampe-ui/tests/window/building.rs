//! Allowing to build, building, and what is there after that.

use common::foreign;
use rampe_core::linked::Linked;
use rampe_core::run::{MadeHere, Outcome};
use rampe_ui::model::{self, Activity, Step};

use super::*;

/// Prints a lot, waits as long as somebody wants, and fails if they want that.
const BUILD: &str = "\
i=0; while [ $i -lt 90 ]; do echo \"line $i\"; i=$((i+1)); done
while [ -e 'GATE/hold' ]; do sleep 0.02; done
echo last words
[ ! -e 'GATE/fail' ] || exit 3
mkdir -p out && cp tools/play out/app
";

/// A window on a computer that has one release of `lab`, and only as source.
struct Shop<'a> {
    screen: Screen<'a>,
    desk: Desk,
    data: Snapshot,
    here: Machine,
    release: ReleaseRef,
    _lab: Machine,
}

impl<'a> Shop<'a> {
    fn open(cx: &'a mut TestAppContext) -> Self {
        let (here, lab) = (Machine::new(), Machine::new());
        let linked: Linked = lab.serve("lab");
        here.store.add_source(&linked).unwrap();
        let build = BUILD.replace("GATE", here.dir.path().to_str().unwrap());
        let says = "needs = \"a shell\"\nbuild = [\"sh\", \"build.sh\", \"one two\"]\nrun.play = [\"out/app\", \"now\"]\n";
        let files: &[(&str, &[u8])] = &[("build.sh", build.as_bytes())];
        let release = lab.publish_source_of("Painted garden", foreign(), says, files);
        let release = there("lab", &release);
        let (desk, data) = open_data(&here, 1);
        let mut screen = Screen::open(cx);
        screen.with(|window, _| window.activate_window());
        screen.show(&data);
        Shop {
            screen,
            desk,
            data,
            here,
            release,
            _lab: lab,
        }
    }

    fn allowed(cx: &'a mut TestAppContext) -> Self {
        let mut shop = Self::open(cx);
        let store = &shop.here.store;
        let question = store.building_question(&id("lab")).unwrap();
        store.allow_building(&question).unwrap();
        // The command did that, and the window sees it.
        shop.wait("allowed", |d, r| state(d, r) == Some(State::NeedsBuilding));
        shop
    }

    fn gate(&self, name: &str, closed: bool) {
        let path = self.here.dir.path().join(name);
        match closed {
            true => std::fs::write(path, "").unwrap(),
            false => std::fs::remove_file(path).unwrap(),
        }
    }

    #[track_caller]
    fn wait(&mut self, what: &str, fits: impl Fn(&Snapshot, &ReleaseRef) -> bool) {
        self.data = self.desk.until(what, |d| fits(d, &self.release));
        self.screen.show(&self.data);
    }

    /// Lets the engine do what was asked for.
    fn pass_on(&mut self) -> Vec<Intent> {
        let all = self.screen.asked.take();
        for intent in all.clone() {
            self.desk.engine.send(intent);
        }
        let quiet = |i: &Intent| matches!(i, Intent::ShowLog(_) | Intent::Measure);
        all.into_iter().filter(|i| !quiet(i)).collect()
    }

    /// Until the build prints its log into the window.
    fn building(&mut self) {
        self.wait("the run", |d, _| {
            d.all_runs().iter().any(|r| r.is_running())
        });
        self.pass_on();
        self.wait("its log", |d, _| {
            d.log
                .as_ref()
                .is_some_and(|(_, log)| log.contains("line 89"))
        });
    }

    fn over(&mut self) {
        self.wait("over", |d, r| {
            let release = d.release(r).unwrap();
            release.activity.is_none() && !d.all_runs().iter().any(|r| r.is_running())
        });
    }
}

#[gpui_kit::test]
fn building_is_allowed_after_a_question(cx: &mut TestAppContext) {
    let mut shop = Shop::open(cx);
    let screen = &mut shop.screen;
    assert!(!screen.has("primary") && !screen.has(("command", 0usize)));
    assert!(screen.label("needs").ends_with("“a shell”"));
    let state = screen.label("state");
    assert!(state.starts_with("There is only source for this computer."));

    screen.click("allow-building");
    // All that the command says, word for word, without the marks of a terminal.
    let question = shop.here.store.building_question(&id("lab")).unwrap();
    let said = screen.label("question");
    let plain = |text: &str| text.replace(['`', '“', '”'], "");
    assert_eq!(plain(&said), plain(&question.text()));
    assert!(said.contains("releases of “lab”"), "{said}");
    assert!(said.contains("If a build fails, what it printed goes back"));
    // Whoever only gets rid of it has agreed to nothing.
    let agree = shortcut("enter");
    for key in ["enter", "escape", "enter", &agree, "space"] {
        if !screen.has("question") {
            screen.click("allow-building");
        }
        screen.with(|window, cx| window.press(key, cx));
        assert_eq!(screen.asked(), [], "{key}");
    }
    if !screen.has("question") {
        screen.click("allow-building");
    }
    screen.click("cancel");
    assert_eq!(screen.asked(), []);
    screen.click("allow-building");
    screen.click("allow");
    assert!(!screen.has("question"));
    let asked = shop.pass_on();
    assert_eq!(asked, [Intent::AllowBuilding(Box::new(question))]);
    shop.wait("allowed", |d, r| {
        super::state(d, r) == Some(State::NeedsBuilding)
    });
    assert!(shop.screen.has("primary") && !shop.screen.has("allow-building"));
}

#[gpui_kit::test]
fn a_release_is_built_and_then_played(cx: &mut TestAppContext) {
    let mut shop = Shop::allowed(cx);
    let release = shop.release.clone();
    let screen = &mut shop.screen;
    // Both commands, before anything runs.
    let build = "Build runs sh build.sh \"one two\"";
    assert_eq!(screen.label(("command", 0usize)), build);
    assert_eq!(screen.label(("command", 1usize)), "Play starts out/app now");
    assert!(screen.label("needs").ends_with("“a shell”"));
    assert!(!screen.has("built-here"));
    shop.gate("hold", true);
    shop.screen.click("primary");
    let ask = |again| Intent::Build {
        release: release.clone(),
        again,
    };
    assert_eq!(shop.pass_on(), [ask(false)]);
    shop.building();
    let screen = &mut shop.screen;
    assert_eq!(screen.label("card"), "Building");
    assert!(screen.label("log").contains("line 89"));
    assert!(!screen.has("primary") && !screen.has("note-area"));
    // It goes on on another page, and nobody has to come back for it.
    screen.view(|view, window, cx| view.go(Section::Settings, window, cx));
    screen.rest();
    shop.gate("hold", false);
    shop.over();
    let screen = &mut shop.screen;
    assert_eq!(screen.section(), Section::Settings);
    assert_eq!(screen.notices(), 1);
    screen.view(|view, window, cx| view.go(Section::Releases, window, cx));
    assert!(!screen.has("note-area") && !screen.has("log"));
    assert_eq!(screen.label("built-here"), "built on this computer");
    assert_eq!(shop.pass_on(), [], "nothing starts by itself");
    let run = shop.data.all_runs()[0].id.clone();

    // Once more, if somebody looks for that.
    let screen = &mut shop.screen;
    screen.click("more");
    for key in ["down", "down", "enter"] {
        screen.with(|window, cx| window.press(key, cx));
    }
    assert_eq!(screen.asked(), [ask(true)]);
    screen.click("primary");
    assert_eq!(shop.pass_on(), [play(&release, "play", None)]);
    shop.wait("played", |d, _| d.all_runs().len() == 2);
    shop.over();
    assert_eq!(shop.data.all_runs()[0].made_here, Some(MadeHere::Run));
    shop.screen.rest();
    // That one is about the app. The build has a note only for whoever looks for it.
    let screen = &mut shop.screen;
    assert!(screen.has("note-area"));
    screen.view(|view, window, cx| view.show_run(run, window, cx));
    assert!(screen.has("note-area"));
    assert!(screen.label("about-run").contains("doesn't start the app"));
}

#[gpui_kit::test]
fn a_failed_build_shows_its_end(cx: &mut TestAppContext) {
    let mut shop = Shop::allowed(cx);
    shop.gate("fail", true);
    shop.gate("hold", true);
    shop.screen.click("primary");
    shop.pass_on();
    shop.building();
    // Somebody reads further up, and what comes doesn't take that away.
    let up = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(200.)));
    shop.screen.with(|window, cx| window.scroll("log", up, cx));
    let offset = |shop: &mut Shop| {
        shop.screen
            .launcher
            .read_with(shop.screen.cx, |view, _| view.log_offset())
    };
    let before = offset(&mut shop);
    assert!(before < px(0.), "it began at its end");
    shop.gate("hold", false);
    shop.over();
    shop.wait("the end", |d, _| {
        d.log
            .as_ref()
            .is_some_and(|(_, log)| log.contains("last words"))
    });
    assert_eq!(offset(&mut shop), before);
    let screen = &mut shop.screen;
    assert_eq!(screen.label("card"), "Ended with error 3");
    assert!(screen.label("log").ends_with("last words"));
    assert!(!screen.has("note-area"), "nobody is asked for a note");
    assert_eq!(screen.notices(), 0, "it is on the screen");
    screen.click("primary");
    assert!(matches!(
        &screen.asked()[..],
        [Intent::Build { again: false, .. }]
    ));
    screen.click("show-log");
    assert_eq!(screen.section(), Section::Runs);
    assert!(screen.has("note-area"));
}

#[gpui_kit::test]
fn a_build_can_be_stopped_and_asks_before_the_window_closes(cx: &mut TestAppContext) {
    let mut shop = Shop::allowed(cx);
    let release = shop.release.clone();
    // Before it has a run.
    let mut early = shop.data.clone();
    let Library::Open(releases) = &mut early.library else {
        unreachable!()
    };
    let step = Step::Source {
        have: 4_000_000,
        size: 8_000_000,
    };
    releases[0].activity = Some(Activity::Building {
        step,
        stopping: false,
    });
    let screen = &mut shop.screen;
    screen.show(&early);
    assert_eq!(
        screen.label("state"),
        "Getting the source, 4.0 MB of 8.0 MB"
    );
    assert!(!screen.has("primary"));
    let close = app::closer(shop.desk.engine.clone(), screen.launcher.clone());
    screen.with(|window, cx| assert!(!close(window, cx)));
    assert!(screen.has("ok"), "it asks");
    screen.click("cancel");
    screen.click("stop-build");
    assert_eq!(screen.asked(), [Intent::StopBuild(release)]);
    screen.show(&shop.data);

    // With one.
    shop.gate("hold", true);
    shop.screen.click("primary");
    shop.pass_on();
    shop.building();
    let screen = &mut shop.screen;
    screen.with(|window, cx| assert!(!close(window, cx)));
    assert!(screen.has("ok"), "it asks");
    screen.click("cancel");
    screen.click("stop");
    let run = shop.data.all_runs()[0].id.clone();
    assert_eq!(shop.pass_on(), [Intent::Stop(run)]);
    shop.over();
    let screen = &mut shop.screen;
    assert_eq!(screen.label("card"), "Stopped");
    assert!(!screen.has("log") && !screen.has("note-area"));
    assert!(screen.has("primary"));
    assert!(matches!(
        shop.data.all_runs()[0].outcome,
        Outcome::Killed { .. }
    ));
}

#[gpui_kit::test]
fn settings_have_a_switch_for_each_source(cx: &mut TestAppContext) {
    let mut shop = Shop::open(cx);
    let lab = id("lab");
    shop.here.publish("For everybody");
    shop.wait("two", |d, _| d.releases().len() == 2);
    let screen = &mut shop.screen;
    screen.view(|view, window, cx| view.go(Section::Settings, window, cx));
    screen.asked();
    assert!(screen.has("building-local"));
    // Of a source without reports nothing goes back.
    screen.click("building-local");
    let said = screen.label("question");
    assert!(said.contains("releases that were published here"), "{said}");
    assert!(!said.contains("goes back"), "{said}");
    screen.click("cancel");
    screen.click("building-lab");
    assert!(screen.label("question").contains("goes back to “lab”"));
    screen.with(|window, cx| window.press("escape", cx));
    assert_eq!(screen.asked(), []);
    screen.click("building-lab");
    screen.click("allow");
    assert_eq!(shop.pass_on().len(), 1);
    let on = |d: &Snapshot| d.source(&id("lab")).unwrap().building;
    shop.wait("on", |d, _| on(d));
    assert!(shop.here.store.allows_building(&lab));
    assert!(!shop.here.store.allows_building(&id("local")));
    // Back without a question.
    shop.screen.click("building-lab");
    assert!(!shop.screen.has("question"));
    assert_eq!(shop.pass_on(), [Intent::ForbidBuilding(lab.clone())]);
    shop.wait("off", |d, _| !on(d));
    assert!(!shop.here.store.allows_building(&lab));
    let source = shop.data.source(&lab).unwrap();
    assert!(source.about_building().starts_with("Not allowed."));
    let whole = model::paragraphs(source.question.as_ref().unwrap());
    assert_eq!(whole.len(), 4);
}
