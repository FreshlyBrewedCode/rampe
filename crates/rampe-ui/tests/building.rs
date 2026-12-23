//! Building a release here and playing what that made, as the engine does it, without a window.

mod common;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::front::Front;
use common::{Desk, Machine, foreign, id, state, there, write_program};
use rampe_core::ahead::{Care, Margin};
use rampe_core::linked::{Linked, Preparation};
use rampe_core::model::Target;
use rampe_core::run::{MadeHere, Outcome, RunRecord};
use rampe_core::store::{ReleaseRef, Store};
use rampe_ui::engine::Pace;
use rampe_ui::model::{Activity, Intent, Run, Sending, Snapshot, SourceKind, State, Step};

/// Waits until somebody lets it go on, and fails if that is what they say.
const BUILD: &str = "\
echo \"begins in $PWD\"
[ -z \"$HOLD\" ] || trap 'echo asked to end; exit 0' TERM
while [ -e 'GATE/hold' ]; do sleep 0.02; done
[ ! -e 'GATE/fail' ] || { echo 'error: no fountain'; exit 3; }
[ ! -e 'GATE/gone' ] || { rm -rf \"$PWD\"; exit 0; }
[ ! -e 'GATE/nothing' ] || exit 0
mkdir -p out && cp app.sh out/app && chmod +x out/app
echo built >> 'GATE/marks'
";

const APP: &str = "#!/bin/sh\necho \"plays $1 as $LOOK\"\necho played >> 'GATE/marks'\n";

const SAYS: &str = "needs = \"a shell\"\nbuild = [\"sh\", \"build.sh\", \"one two\"]\nrun.play = [\"out/app\", \"play it\"]\n";

/// A computer that has releases of `lab`, and nobody has allowed to build them yet.
struct Scene {
    here: Machine,
    lab: Machine,
    linked: Linked,
}

impl Scene {
    fn new() -> Self {
        let (here, lab) = (Machine::new(), Machine::new());
        let linked = lab.serve("lab");
        here.store.add_source(&linked).unwrap();
        Scene { here, lab, linked }
    }

    fn gate(&self, name: &str) -> PathBuf {
        self.here.dir.path().join(name)
    }

    fn open(&self, name: &str) {
        fs::remove_file(self.gate(name)).unwrap();
    }

    fn close(&self, name: &str) {
        fs::write(self.gate(name), "").unwrap();
    }

    fn publish_that(&self, title: &str, says: &str, more: &[(&str, &[u8])]) -> ReleaseRef {
        let gate = self.here.dir.path().to_str().unwrap();
        let [build, app] = [BUILD, APP].map(|text| text.replace("GATE", gate));
        let files = [
            ("build.sh", build.as_bytes()),
            ("app.sh", app.as_bytes()),
            ("title", title.as_bytes()),
        ];
        let files = [&files[..], more].concat();
        let release = self.lab.publish_source_of(title, foreign(), says, &files);
        there("lab", &release)
    }

    fn publish(&self, title: &str) -> ReleaseRef {
        self.publish_that(title, SAYS, &[])
    }

    fn allow(&self) {
        let question = self.here.store.building_question(&id("lab")).unwrap();
        self.here.store.allow_building(&question).unwrap();
    }

    /// All that ran, in its order.
    fn marks(&self) -> Vec<String> {
        let marks = fs::read_to_string(self.gate("marks")).unwrap_or_default();
        marks.lines().map(str::to_owned).collect()
    }

    fn log(&self, run: &Run) -> String {
        fs::read_to_string(run.folder.join("output.log")).unwrap()
    }

    fn runs(&self) -> Vec<RunRecord> {
        self.here.store.runs().unwrap()
    }

    /// What is in the directory for what was built.
    fn made(&self) -> Vec<PathBuf> {
        let entries = fs::read_dir(self.here.root().join("made-here"));
        let entries = entries.into_iter().flatten();
        entries.map(|entry| entry.unwrap().path()).collect()
    }
}

fn build(desk: &Desk, release: &ReleaseRef, again: bool) {
    let release = release.clone();
    desk.engine.send(Intent::Build { release, again });
}

fn activity(data: &Snapshot, release: &ReleaseRef) -> Option<Activity> {
    data.release(release)?.activity
}

fn problem(data: &Snapshot, release: &ReleaseRef) -> Option<(&'static str, String)> {
    let problem = data.release(release)?.problem.clone()?;
    Some((problem.heading, problem.text))
}

/// The build that runs at the moment, once it has printed something.
fn running(desk: &mut Desk, release: &ReleaseRef) -> Run {
    let step = Step::Running;
    let data = desk.until("it is being built", |d| {
        let is_built =
            matches!(activity(d, release), Some(Activity::Building { step: s, .. }) if s == step);
        is_built && d.all_runs().iter().any(|r| r.is_running() && r.is_build())
    });
    let run = data.all_runs().iter().find(|r| r.is_running()).unwrap();
    let log = run.folder.join("output.log");
    let start = Instant::now();
    while !fs::read_to_string(&log).is_ok_and(|log| log.contains("begins in")) {
        assert!(start.elapsed() < Duration::from_secs(20), "it never begins");
        std::thread::sleep(Duration::from_millis(10));
    }
    run.clone()
}

#[track_caller]
fn refused(desk: &mut Desk, release: &ReleaseRef, what: &str, why: &str) -> Snapshot {
    let data = desk.until(why, |d| problem(d, release).is_some());
    let (heading, text) = problem(&data, release).unwrap();
    assert_eq!(heading, what, "{text}");
    assert!(text.contains(why), "{why}: {text}");
    data
}

#[test]
fn a_release_is_allowed_built_and_played() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    let mut desk = Desk::at(scene.here.root());
    let is =
        |state: State| move |d: &Snapshot| self::state(d, &release_of(d)) == Some(state.clone());
    let data = desk.until("not allowed", is(State::BuildingNotAllowed));
    let shown = data.release(&release).unwrap();
    assert!(!shown.can_start() && !shown.can_build());
    assert!(
        shown
            .explain()
            .contains("isn't allowed for the releases of lab")
    );
    assert_eq!(shown.commands(), []);

    // Whatever somebody presses in an old window.
    build(&desk, &release, false);
    refused(&mut desk, &release, "It wasn't built", "isn't allowed");
    assert!(!scene.here.store.has_file(&source_of(&scene, &release)));

    let source = data.source(&id("lab")).unwrap();
    assert_eq!(
        (source.building, &source.kind),
        (false, &SourceKind::Server)
    );
    let question = source.question.clone().unwrap();
    desk.engine.send(Intent::AllowBuilding(Box::new(question)));
    let data = desk.until("allowed", is(State::NeedsBuilding));
    assert!(data.source(&id("lab")).unwrap().building);
    assert_eq!(problem(&data, &release), None, "that was before");
    let shown = data.release(&release).unwrap();
    assert!(shown.can_build() && !shown.can_start());
    let text = shown.explain();
    assert!(text.contains("Build gets it from lab"), "{text}");
    let commands = [
        ("Build runs", vec!["sh", "build.sh", "\"one two\""]),
        ("Play starts", vec!["out/app", "\"play it\""]),
    ];
    let commands = commands.map(|(what, command)| {
        let command = command.into_iter().map(str::to_owned).collect::<Vec<_>>();
        (what.to_owned(), command)
    });
    assert_eq!(shown.commands(), commands);
    assert_eq!(shown.needs().unwrap().1, "“a shell”");

    // Play is no way to build it.
    desk.play(&release, "play", None);
    refused(&mut desk, &release, "It didn't start", "rampe build");
    assert!(scene.runs().is_empty() && scene.made().is_empty());

    scene.close("hold");
    build(&desk, &release, false);
    // A second click is no second build.
    build(&desk, &release, false);
    let run = running(&mut desk, &release);
    desk.engine.send(Intent::ShowLog(Some(run.id.clone())));
    let data = desk.until("its log", |d| {
        d.log
            .as_ref()
            .is_some_and(|(_, log)| log.contains("begins in"))
    });
    assert_eq!(data.run(&run.id).unwrap().outcome(), "Building");
    assert_eq!(problem(&data, &release), None);
    scene.open("hold");
    let data = desk.until("built", is(State::BuiltHere));
    let data = match activity(&data, &release) {
        None => data,
        Some(_) => desk.until("over", |d| activity(d, &release).is_none()),
    };
    assert!(data.release(&release).unwrap().can_start());
    assert_eq!(scene.marks(), ["built"], "nothing starts by itself");
    let log = scene.log(&run);
    let second = log.lines().nth(1).unwrap();
    assert!(second.starts_with("[rampe: PATH="), "{log}");
    assert!(second.contains("from the login shell /"), "{log}");

    desk.play(&release, "play", None);
    let data = desk.until("played", |d| {
        activity(d, &release).is_none() && d.all_runs().len() == 2
    });
    let played = &data.all_runs()[0];
    assert_eq!(played.made_here, Some(MadeHere::Run));
    assert_eq!(played.outcome, Outcome::Exited { code: 0 });
    let log = scene.log(played);
    assert!(log.contains("plays play it"), "{log}");
    assert!(
        log.lines().nth(1).unwrap().starts_with("[rampe: PATH="),
        "{log}"
    );
    assert_eq!(scene.marks(), ["built", "played"]);

    // Once more only if somebody says so.
    build(&desk, &release, false);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(scene.marks(), ["built", "played"]);
    build(&desk, &release, true);
    desk.until("built again", |d| {
        activity(d, &release).is_none() && d.all_runs().len() == 3
    });
    assert_eq!(scene.marks(), ["built", "played", "built"]);
}

/// The only release that there is.
fn release_of(data: &Snapshot) -> ReleaseRef {
    let only = data.releases().first().map(|r| r.id.clone());
    only.unwrap_or_else(|| ReleaseRef {
        source: id("none"),
        app: id("none"),
        release: id("none"),
    })
}

fn source_of(scene: &Scene, release: &ReleaseRef) -> rampe_core::model::BlobId {
    let source = scene.here.store.trusted(&release.source).unwrap();
    let release = source.release(&release.app, &release.release).unwrap();
    release.record().source().unwrap().sha256.clone()
}

/// It is asked for at the moment when something begins, whatever the window shows.
#[test]
fn a_permission_that_is_taken_back_counts_at_once() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    let mut desk = Desk::at(scene.here.root());
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    let forbid = || scene.here.store.forbid_building(&id("lab")).unwrap();
    // While the page is open, by the command.
    assert!(forbid());
    build(&desk, &release, false);
    refused(&mut desk, &release, "It wasn't built", "isn't allowed");
    desk.until("not allowed", |d| {
        state(d, &release) == Some(State::BuildingNotAllowed)
    });
    assert!(scene.made().is_empty());

    // While it is built, here. That goes on, and what it makes doesn't start.
    scene.allow();
    scene.close("hold");
    build(&desk, &release, false);
    let run = running(&mut desk, &release);
    desk.engine.send(Intent::ForbidBuilding(id("lab")));
    desk.until("not allowed any more", |d| {
        !d.source(&id("lab")).unwrap().building
    });
    scene.open("hold");
    let data = desk.until("over", |d| activity(d, &release).is_none());
    assert_eq!(state(&data, &release), Some(State::BuildingNotAllowed));
    assert!(data.run(&run.id).unwrap().outcome.is_success());
    let desk_play = |desk: &mut Desk| {
        desk.play(&release, "play", None);
        refused(desk, &release, "It didn't start", "isn't allowed");
    };
    desk_play(&mut desk);
    assert_eq!(scene.marks(), ["built"]);

    // Between the build and Play.
    scene.allow();
    let data = desk.until("built here", |d| {
        state(d, &release) == Some(State::BuiltHere)
    });
    assert!(data.release(&release).unwrap().can_start());
    forbid();
    desk_play(&mut desk);
    assert_eq!(scene.marks(), ["built"]);
    assert_eq!(scene.runs().len(), 1);
}

#[test]
fn an_agreement_is_for_the_source_that_it_was_about() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    let mut desk = Desk::at(scene.here.root());
    let data = desk.until("its release", |d| state(d, &release).is_some());
    let question = data.source(&id("lab")).unwrap().question.clone().unwrap();
    // Somebody reads the question for a while.
    let store = &scene.here.store;
    store.remove_source(&id("lab")).unwrap();
    let other = Machine::new();
    let linked = other.serve("lab");
    store.add_source(&linked).unwrap();
    desk.engine.send(Intent::AllowBuilding(Box::new(question)));
    desk.until_told("That wasn't saved.");
    assert!(!store.allows_building(&id("lab")));
}

#[test]
fn a_source_that_goes_while_it_is_built_starts_nothing() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    scene.close("hold");
    let mut desk = Desk::at(scene.here.root());
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    build(&desk, &release, false);
    running(&mut desk, &release);
    // This version doesn't let it go.
    desk.engine
        .send(Intent::RenameServer(id("lab"), id("attic")));
    desk.until_told("can't be renamed now");
    desk.engine.send(Intent::ForgetServer(id("lab")));
    let start = Instant::now();
    while desk.told.len() < 2 {
        assert!(start.elapsed() < Duration::from_secs(20));
        desk.until("something", |_| true);
        desk.told.retain(|notice| notice.bad);
    }
    assert!(desk.told[1].text.contains("run"), "{:?}", desk.told);

    // Another one does, and gives the name to another server.
    let sources = scene.here.root().join("sources");
    fs::rename(sources.join("lab.toml"), sources.join("attic.toml")).unwrap();
    let other = Machine::new();
    let text = fs::read_to_string(sources.join("attic.toml")).unwrap();
    let key = |machine: &Machine| machine.store.public_key().unwrap().to_string();
    let text = text.replace(&key(&scene.lab), &key(&other));
    fs::write(sources.join("lab.toml"), text).unwrap();
    scene.open("hold");
    let data = desk.until("over", |d| {
        activity(d, &release).is_none() && !d.all_runs().iter().any(Run::is_running)
    });
    let refused_now = matches!(state(&data, &release), Some(State::Refused { .. }));
    assert!(refused_now, "{:?}", state(&data, &release));
    desk.play(&release, "play", None);
    refused(&mut desk, &release, "It didn't start", "");
    assert_eq!(scene.marks(), ["built"]);
}

#[test]
fn a_build_of_another_window_is_seen_and_not_disturbed() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    // Made of the same source, so what is built for one is there for the other.
    let twin = scene.publish_that("Painted garden", SAYS, &[]);
    scene.allow();
    scene.close("hold");
    let [mut one, mut two] = [Desk::at(scene.here.root()), Desk::at(scene.here.root())];
    for desk in [&mut one, &mut two] {
        desk.until("both", |d| state(d, &twin) == Some(State::NeedsBuilding));
    }
    build(&one, &release, false);
    let run = running(&mut one, &release);
    // The other one says so, and has no way to stop it.
    let seen = running(&mut two, &release);
    assert_eq!((&seen.id, seen.here), (&run.id, false));
    two.engine.send(Intent::Stop(run.id.clone()));
    two.engine.send(Intent::StopBuild(release.clone()));
    build(&two, &release, true);
    refused(&mut two, &release, "It wasn't built", "is being built");
    build(&one, &twin, false);
    refused(&mut one, &twin, "It wasn't built", "is being built");
    two.play(&twin, "play", None);
    refused(&mut two, &twin, "It didn't start", "");
    // Whoever closes the other window ends nothing of this one.
    two.engine.stop_all();
    scene.open("hold");
    let data = one.until("built", |d| {
        activity(d, &release).is_none() && state(d, &release) == Some(State::BuiltHere)
    });
    assert_eq!(state(&data, &twin), Some(State::BuiltHere));
    assert_eq!(scene.marks(), ["built"]);
}

#[test]
fn a_build_that_fails_says_so_here_and_there() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    scene.close("fail");
    let mut desk = Desk::at(scene.here.root());
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    build(&desk, &release, false);
    let data = desk.until("sent", |d| {
        let runs = d.all_runs();
        runs.first()
            .is_some_and(|r| r.sending == Some(Sending::Sent))
            && activity(d, &release).is_none()
    });
    let run = &data.all_runs()[0];
    assert_eq!(run.outcome(), "Ended with error 3");
    assert!(run.shows_log() && !run.stopped);
    let shown = data.release(&release).unwrap();
    assert_eq!(
        (&shown.state, &shown.problem),
        (&State::NeedsBuilding, &None)
    );
    assert!(scene.made().is_empty());
    // Whoever published it hears that, with what it printed.
    let there = scene.lab.store.run(run.id.as_str()).unwrap();
    assert_eq!(there.made_here, Some(MadeHere::Build));
    let log = scene.lab.store.log_end(&run.id, 9).unwrap();
    assert!(log.contains("error: no fountain") && log.contains("[rampe: PATH="));

    scene.open("fail");
    build(&desk, &release, false);
    desk.until("built", |d| state(d, &release) == Some(State::BuiltHere));
    assert_eq!(scene.lab.store.runs().unwrap().len(), 1, "that is no news");
}

#[test]
fn what_a_build_needs_and_makes_may_not_be_there() {
    let scene = Scene::new();
    scene.allow();
    let says = "build = [\"nowhere-at-all\"]\nrun.play = [\"out/app\"]\n";
    let no_tool = scene.publish_that("No tool", says, &[]);
    let release = scene.publish("Painted garden");
    let mut desk = Desk::at(scene.here.root());
    desk.until("both", |d| {
        let is = |r| state(d, r) == Some(State::NeedsBuilding);
        is(&no_tool) && is(&release)
    });
    build(&desk, &no_tool, false);
    refused(
        &mut desk,
        &no_tool,
        "It wasn't built",
        "no program “nowhere-at-all”",
    );
    let data = desk.until("sent", |d| {
        let runs = d.all_runs();
        runs.first()
            .is_some_and(|r| r.sending == Some(Sending::Sent))
    });
    let run = &data.all_runs()[0];
    assert_eq!(run.outcome(), "Did not start");
    assert!(scene.log(run).contains("[rampe: PATH="));

    // It ends well and has removed the directory that it was in.
    scene.close("gone");
    build(&desk, &release, false);
    refused(&mut desk, &release, "It wasn't built", "is gone");
    scene.open("gone");
    // It ends well and has made nothing.
    scene.close("nothing");
    build(&desk, &release, false);
    desk.until("built", |d| {
        state(d, &release) == Some(State::BuiltHere) && activity(d, &release).is_none()
    });
    desk.play(&release, "play", None);
    let data = refused(
        &mut desk,
        &release,
        "It didn't start",
        "“out/app” isn't there",
    );
    // Then it can be built once more.
    assert!(data.release(&release).unwrap().can_build());
    scene.open("nothing");
    build(&desk, &release, true);
    let runs = data.all_runs().len();
    desk.until("built again", |d| {
        activity(d, &release).is_none() && d.all_runs().len() > runs
    });
    assert_eq!(scene.marks(), ["built"]);
}

#[test]
fn without_a_command_the_source_is_all() {
    let scene = Scene::new();
    scene.allow();
    let release = scene.publish_that("Painted garden", "run.play = [\"tools/play\"]\n", &[]);
    let mut desk = Desk::at(scene.here.root());
    let data = desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    let commands = data.release(&release).unwrap().commands();
    assert!(commands[0].1[0].starts_with("nothing, the source"));
    build(&desk, &release, false);
    let data = desk.until("built", |d| {
        state(d, &release) == Some(State::BuiltHere) && activity(d, &release).is_none()
    });
    assert!(data.all_runs().is_empty());
}

#[test]
fn a_build_can_be_stopped_at_any_time() {
    let scene = Scene::new();
    let mut noise = vec![0u8; 4 * 1024 * 1024];
    let mut state_of_noise = 1u64;
    for byte in &mut noise {
        // Nothing that gets smaller when it is packed.
        state_of_noise ^= state_of_noise << 13;
        state_of_noise ^= state_of_noise >> 7;
        state_of_noise ^= state_of_noise << 17;
        *byte = state_of_noise as u8;
    }
    let release = scene.publish_that("Painted garden", SAYS, &[("noise", &noise)]);
    // The store on this computer gets it through something that can be slow.
    let store = &scene.here.store;
    let address = scene.linked.url.to_string();
    let address = address
        .strip_prefix("http://")
        .unwrap()
        .trim_end_matches('/');
    let front = Front::start(address.parse().unwrap(), Duration::ZERO, |_| None);
    store.remove_source(&id("lab")).unwrap();
    let linked = Linked {
        url: format!("http://{}", front.address).parse().unwrap(),
        ..scene.linked.clone()
    };
    store.add_source(&linked).unwrap();
    scene.allow();
    front.slow_down(true);
    let shell = scene.gate("shell");
    write_program(&shell, "[ ! -e \"$0-slow\" ] || sleep 60; eval \"$3\"");
    let mut desk = Desk::with_shell(scene.here.root(), Pace::default(), shell);
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });

    // While the source comes.
    build(&desk, &release, false);
    let data = desk.until("some of it", |d| {
        let step = activity(d, &release);
        matches!(
            step,
            Some(Activity::Building {
                step: Step::Source { have: 1.., .. },
                ..
            })
        )
    });
    let text = data.release(&release).unwrap().explain();
    assert!(text.starts_with("Getting the source, "), "{text}");
    desk.engine.send(Intent::StopBuild(release.clone()));
    let data = desk.until("stopped", |d| activity(d, &release).is_none());
    assert_eq!(problem(&data, &release), None, "nobody has to hear that");
    front.slow_down(false);

    // While the shell is asked.
    scene.close("shell-slow");
    build(&desk, &release, false);
    desk.until("the source is there", |d| {
        let step = activity(d, &release);
        matches!(
            step,
            Some(Activity::Building {
                step: Step::Unpacking,
                ..
            })
        ) && d.release(&release).unwrap().stored
            && store.has_file(&source_of(&scene, &release))
    });
    let start = Instant::now();
    desk.engine.send(Intent::StopBuild(release.clone()));
    desk.until("stopped", |d| activity(d, &release).is_none());
    assert!(start.elapsed() < Duration::from_secs(4));
    scene.open("shell-slow");
    assert!(scene.runs().is_empty() && scene.made().is_empty());

    // While it runs. It ends well when it is asked to end, and that counts for nothing.
    let says = SAYS.replace(
        "\"sh\", \"build.sh\"",
        "\"sh\", \"-c\", \"HOLD=1 . ./build.sh\"",
    );
    let polite = scene.publish_that("Polite", &says, &[]);
    desk.until("the next one", |d| {
        state(d, &polite) == Some(State::NeedsBuilding)
    });
    scene.close("hold");
    build(&desk, &polite, false);
    let run = running(&mut desk, &polite);
    desk.engine.send(Intent::Stop(run.id.clone()));
    let data = desk.until("stopped", |d| activity(d, &polite).is_none());
    let run = data.run(&run.id).unwrap();
    assert_eq!(run.outcome, Outcome::Exited { code: 0 });
    assert_eq!(
        (run.outcome().as_str(), run.shows_log()),
        ("Stopped", false)
    );
    assert_eq!(state(&data, &polite), Some(State::NeedsBuilding));
    assert_eq!(run.sending, None, "it isn't what its publisher did wrong");
    assert!(scene.made().is_empty() && scene.marks().is_empty());
}

#[test]
fn a_window_that_closes_ends_its_builds() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    scene.close("hold");
    let shell = scene.gate("shell");
    write_program(&shell, "[ ! -e \"$0-slow\" ] || sleep 60; eval \"$3\"");
    let mut desk = Desk::with_shell(scene.here.root(), Pace::default(), shell);
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    build(&desk, &release, false);
    running(&mut desk, &release);
    desk.engine.stop_all();
    let runs = scene.runs();
    assert!(
        matches!(runs[0].outcome, Outcome::Killed { .. }),
        "{runs:?}"
    );
    assert!(scene.made().is_empty());
    // Also if it has only begun to get ready.
    scene.close("shell-slow");
    build(&desk, &release, false);
    let start = Instant::now();
    desk.engine.stop_all();
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(scene.runs().len(), 1);
    assert!(scene.made().is_empty() && scene.marks().is_empty());
}

#[test]
fn source_that_nobody_has_any_more_is_not_built() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    let mut desk = Desk::at(scene.here.root());
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    let theirs = ReleaseRef {
        source: id(Store::LOCAL),
        ..release.clone()
    };
    scene.lab.publish("For everybody");
    let policy = scene.lab.root().join("policy.toml");
    fs::write(policy, "keep_newest = 1\nkeep_days = 0\n").unwrap();
    let now = jiff::Timestamp::now() + Duration::from_secs(3 * 24 * 60 * 60);
    scene.lab.store.clean_by_policy(now, false).unwrap();
    let expired = scene.lab.store.trusted(&theirs.source).unwrap();
    let expired = expired.release(&theirs.app, &theirs.release).unwrap();
    assert!(scene.lab.store.source_is_gone(&expired, &Target::current()));
    build(&desk, &release, false);
    refused(&mut desk, &release, "It wasn't built", "");
    let data = desk.until("expired", |d| state(d, &release) == Some(State::Expired));
    let shown = data.release(&release).unwrap();
    assert!(!shown.can_build() && !shown.can_start());
    assert!(scene.runs().is_empty() && scene.made().is_empty());
}

#[test]
fn whoever_builds_on_a_full_disk_is_warned() {
    let scene = Scene::new();
    let release = scene.publish("Painted garden");
    scene.allow();
    let margin = Margin {
        bytes: u64::MAX / 4,
        percent: 101,
    };
    let care = Care {
        margin,
        ..Care::default()
    };
    let pace = Pace {
        care,
        ..Pace::default()
    };
    let mut desk = Desk::with(scene.here.root(), pace);
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    build(&desk, &release, false);
    desk.until_told("With “Painted garden” its disk gets full");
    desk.until("built", |d| state(d, &release) == Some(State::BuiltHere));
}

/// Allowed is not asked for.
#[test]
fn nothing_is_built_or_fetched_by_itself() {
    let scene = Scene::new();
    let store = &scene.here.store;
    let prepared = {
        let change = rampe_core::linked::SourceChange {
            new_apps: Some(Preparation::All),
            ..Default::default()
        };
        store.change_source(&id("lab"), &change).unwrap();
        let release = scene.lab.publish("For everybody");
        there("lab", &release)
    };
    let release = scene.publish("Painted garden");
    scene.allow();
    let pace = Pace {
        calm: Duration::from_millis(50),
        ..Pace::default()
    };
    let mut desk = Desk::with(scene.here.root(), pace);
    desk.until("the other one is prepared", |d| {
        state(d, &prepared) == Some(State::Ready)
    });
    std::thread::sleep(Duration::from_secs(1));
    let data = desk.until("as before", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    assert!(!store.has_file(&source_of(&scene, &release)));
    assert!(data.all_runs().is_empty() && scene.made().is_empty());
}

/// What a Mac tells a program that was opened from the Finder isn't what its person has.
#[test]
fn tools_are_found_where_the_login_shell_finds_them() {
    let scene = Scene::new();
    let says =
        "build = [\"rampe-test-tool\", \"build\"]\nrun.play = [\"rampe-test-tool\", \"play\"]\n";
    // One that the release brings doesn't count.
    let trap = b"#!/bin/sh\nexit 9\n";
    let release = scene.publish_that("Painted garden", says, &[("tools/rampe-test-tool", trap)]);
    scene.allow();
    let tools = scene.gate("my tools");
    fs::create_dir(&tools).unwrap();
    write_program(&tools.join("rampe-test-tool"), "echo \"tool $1\"");
    let shell = scene.gate("shell");
    let path = format!("{}:tools:/usr/bin:/bin", tools.display());
    write_program(
        &shell,
        &format!("echo 'Welcome! PATH=/nowhere'; PATH='{path}'; eval \"$3\"; echo Bye"),
    );
    let mut desk = Desk::with_shell(scene.here.root(), Pace::default(), shell.clone());
    desk.until("needs building", |d| {
        state(d, &release) == Some(State::NeedsBuilding)
    });
    build(&desk, &release, false);
    desk.until("built", |d| {
        state(d, &release) == Some(State::BuiltHere) && activity(d, &release).is_none()
    });
    desk.play(&release, "play", None);
    let data = desk.until("played", |d| {
        d.all_runs().len() == 2 && activity(d, &release).is_none()
    });
    let path = format!("PATH=\"{}:/usr/bin:/bin\"", tools.display());
    for (run, does) in data.all_runs().iter().zip(["play", "build"]) {
        let log = scene.log(run);
        assert!(
            log.contains(&path) && log.contains(shell.to_str().unwrap()),
            "{log}"
        );
        assert!(log.ends_with(&format!("]\ntool {does}\n")), "{log}");
    }

    // A shell that never answers is no reason not to build.
    write_program(&shell, "sleep 60");
    let start = Instant::now();
    build(&desk, &release, true);
    refused(&mut desk, &release, "It wasn't built", "rampe-test-tool");
    let took = start.elapsed().as_secs();
    assert!((4..15).contains(&took), "{took}");
    let data = desk.until("its log", |d| d.all_runs().len() == 3);
    let log = scene.log(&data.all_runs()[0]);
    assert!(log.contains("took too long"), "{log}");
}
