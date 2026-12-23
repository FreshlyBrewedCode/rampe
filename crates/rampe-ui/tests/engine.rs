//! The engine and the view model on temporary stores, without a window.

mod common;
#[path = "../../rampe-core/tests/common/github.rs"]
mod github;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use common::front::{Front, TOO_OLD};
use common::{Desk, Machine, id, state, there};
use rampe_core::ahead::{Care, Margin};
use rampe_core::cleanup::Settings;
use rampe_core::linked::{Linked, Preparation};
use rampe_core::model::{Id, Target};
use rampe_core::repositories::LinkedRepository;
use rampe_core::run;
use rampe_core::run::Outcome;
use rampe_core::store::{ReleaseRef, Store};
use rampe_ui::engine::Pace;
use rampe_ui::model::{
    Ahead, Intent, Kept, Library, Place, Release, Sending, Snapshot, State, Where,
};
use rampe_ui::settings::{Changing, PolicyChange, Saving};
use serde_json::{Value, json};

fn kept<'a>(data: &'a Snapshot, at: &Where) -> Option<&'a Kept> {
    let place = data.storage.iter().find(|p: &&Place| p.at == *at)?;
    place.kept.as_ref()?.as_ref().ok()
}

fn titles(data: &Snapshot) -> Vec<&str> {
    data.releases().iter().map(|r| r.title.as_str()).collect()
}

#[test]
fn a_store_that_is_not_there_is_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    let mut desk = Desk::at(root.clone());
    desk.until("missing", |d| matches!(d.library, Library::Missing(_)));
    assert!(!root.exists());

    fs::create_dir(&root).unwrap();
    fs::write(root.join("holiday.jpg"), "").unwrap();
    let data = desk.until("broken", |d| matches!(d.library, Library::Broken { .. }));
    let Library::Broken { reason, .. } = data.library else {
        unreachable!()
    };
    assert_eq!(reason, "It is not empty and not a Rampe store.");

    fs::remove_file(root.join("holiday.jpg")).unwrap();
    Store::open(&root).unwrap();
    let data = desk.until("open", |d| matches!(d.library, Library::Open(_)));
    assert!(data.releases().is_empty());
}

#[test]
fn what_another_process_does_appears() {
    let machine = Machine::new();
    let mut desk = Desk::at(machine.root());
    desk.until("empty", |d| matches!(d.library, Library::Open(_)));
    let old = machine.publish("Softer shadows");
    let new = machine.publish("Painted garden");
    let foreign = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    };
    let other = machine.publish_for("For the others", foreign);
    let data = desk.until("three", |d| d.releases().len() == 3);
    assert_eq!(state(&data, &new), Some(State::Ready));
    assert_eq!(state(&data, &other), Some(State::OtherPlatform));

    machine.tamper(&old);
    machine.store.set_pinned(&new, true).unwrap();
    let data = desk.until("refused", |d| {
        matches!(state(d, &old), Some(State::Refused { .. }))
    });
    let refused = data.release(&old).unwrap();
    assert!(!refused.can_start() && refused.details.is_none());
    // Nothing that the changed record says is shown.
    assert_eq!(
        (&*refused.title, &*refused.app),
        ("Refused release", "Sunward Court")
    );
    assert!(data.release(&new).unwrap().pinned);
    machine.store.remove(&old).unwrap();
    desk.until("removed", |d| d.release(&old).is_none());
}

#[test]
fn source_alone_does_not_start_even_when_asked() {
    let machine = Machine::new();
    let here = machine.publish_with_source("For everybody", Target::current().as_str());
    let foreign = match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    };
    let other = machine.publish_with_source("For the others", foreign);
    let mut desk = Desk::at(machine.root());
    let data = desk.until("two", |d| d.releases().len() == 2);
    assert_eq!(state(&data, &here), Some(State::Ready));
    assert_eq!(state(&data, &other), Some(State::OtherPlatform));
    for release in [&here, &other] {
        let details = data.release(release).unwrap().details.as_ref().unwrap();
        assert!(details.source.is_some());
    }
    let only_source = data.release(&other).unwrap();
    assert!(!only_source.can_start());
    assert!(only_source.explain().contains("carries its source"));

    desk.play(&other, "play", None);
    let data = desk.until("the reason", |d| {
        d.release(&other).is_some_and(|r| r.problem.is_some())
    });
    let problem = data.release(&other).unwrap().problem.clone().unwrap();
    assert!(problem.text.contains("carries its source"), "{problem:?}");
    assert_eq!(state(&data, &other), Some(State::OtherPlatform));
    assert!(machine.store.runs().unwrap().is_empty());
}

#[test]
fn a_release_that_needs_building_says_so_and_does_not_start() {
    let machine = Machine::new();
    let (here, foreign) = (Target::current(), foreign());
    let run = "needs = \"Godot 4.5\"\nrun.play = [\"tools/play\"]\n";
    let needs = machine.publish_source_that_says("Needs building", foreign, run);
    let only_there = format!("targets = [\"{foreign}\"]\n{run}");
    let elsewhere = machine.publish_source_that_says("Built elsewhere", foreign, &only_there);
    let built = machine.publish_source_that_says("Built", here.as_str(), run);
    let mut desk = Desk::at(machine.root());
    let data = desk.until("three", |d| d.releases().len() == 3);
    assert_eq!(state(&data, &built), Some(State::Ready));
    assert_eq!(state(&data, &elsewhere), Some(State::OtherPlatform));
    let text = data.release(&elsewhere).unwrap().explain();
    assert!(text.contains("can be built only on"), "{text}");
    assert_eq!(state(&data, &needs), Some(State::BuildingNotAllowed));
    let release = data.release(&needs).unwrap();
    assert!(!release.can_start());
    let text = release.explain();
    for part in ["only source for this computer", "can't do that yet"] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // What the publisher wrote is never in a sentence of Rampe's own.
    assert!(!text.contains("Godot"), "{text}");
    let (heading, words) = release.needs().unwrap();
    assert!(heading.ends_with("in the words of its publisher on this computer:"));
    assert_eq!(words, "“Godot 4.5”");
    assert!(data.release(&elsewhere).unwrap().needs().is_none());

    desk.play(&needs, "play", None);
    let data = desk.until("the reason", |d| {
        d.release(&needs).is_some_and(|r| r.problem.is_some())
    });
    let problem = data.release(&needs).unwrap().problem.clone().unwrap();
    let how = "rampe source set local --build on";
    assert!(problem.text.contains(how), "{problem:?}");
    assert_eq!(state(&data, &needs), Some(State::BuildingNotAllowed));
    assert!(machine.store.runs().unwrap().is_empty());

    // The window shows the same where the command could build it or has done that, and starts
    // nothing.
    let store = &machine.store;
    let question = store.building_question(&needs.source).unwrap();
    store.allow_building(&question).unwrap();
    let source = store.trusted(&needs.source).unwrap();
    let release = source.release(&needs.app, &needs.release).unwrap();
    for built in [false, true] {
        if built {
            let making = store.start_making(&source, &release, &here, false, &|| true);
            let making = making.unwrap().unwrap();
            let done = run::build(store, making, false, run::Limits::default(), None);
            assert!(done.unwrap().is_none());
        }
        let mut desk = Desk::at(machine.root());
        let data = desk.until("three", |d| d.releases().len() == 3);
        let shown = data.release(&needs).unwrap();
        assert_eq!(shown.state, State::BuildingNotAllowed);
        assert!(!shown.can_start() && shown.explain().contains("only source for this computer"));
        desk.play(&needs, "play", None);
        let data = desk.until("the reason", |d| {
            d.release(&needs).is_some_and(|r| r.problem.is_some())
        });
        let problem = data.release(&needs).unwrap().problem.clone().unwrap();
        let how = if built { "rampe run" } else { "rampe build" };
        assert!(problem.text.contains(how), "{problem:?}");
        assert!(store.runs().unwrap().is_empty());
    }
}

#[test]
fn what_a_record_says_wrongly_of_its_source_is_refused() {
    type Change = fn(&mut Value);
    let cases: [(Change, &str); 6] = [
        (|_| (), ""),
        (|r| r["format"] = json!(2), "came with format 3"),
        (|r| r["source"]["dir"] = json!("../x"), "relative path"),
        (
            |r| r["source"]["left_out"] = json!(["b", "a"]),
            "not in order",
        ),
        (
            |r| r["source"]["run"] = json!({"fly": ["sh"]}),
            "not an action",
        ),
        (|r| r["source"]["surprise"] = json!(1), "unknown field"),
    ];
    let machine = Machine::new();
    let says = "needs = \"a shell\"\nrun.play = [\"tools/play\"]\n";
    let changed = cases.map(|(change, reason)| {
        let title = format!("Changed: {reason}");
        let release = machine.publish_source_that_says(&title, foreign(), says);
        machine.sign_changed(&release, change);
        (release, reason)
    });
    let mut desk = Desk::at(machine.root());
    let data = desk.until("all", |d| d.releases().len() == changed.len());
    for (release, reason) in &changed {
        match state(&data, release).unwrap() {
            // Signing it again alone does no harm.
            State::BuildingNotAllowed => assert_eq!(*reason, ""),
            State::Refused { reason: why } => {
                assert!(
                    !reason.is_empty() && why.contains(reason),
                    "{reason}: {why}"
                );
                let shown = data.release(release).unwrap();
                assert!(!shown.can_start() && shown.details.is_none());
            }
            other => panic!("{reason}: {other:?}"),
        }
    }
}

fn foreign() -> &'static str {
    match cfg!(target_os = "macos") {
        true => "linux-x86_64",
        false => "macos-arm64",
    }
}

#[test]
fn a_refused_release_does_not_start_even_when_asked() {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    machine.tamper(&release);
    let mut desk = Desk::at(machine.root());
    desk.play(&release, "play", None);
    let data = desk.until("the reason", |d| {
        d.release(&release).is_some_and(|r| r.problem.is_some())
    });
    let problem = data.release(&release).unwrap().problem.clone().unwrap();
    assert!(problem.text.contains("refused"), "{problem:?}");
    assert!(machine.store.runs().unwrap().is_empty());
}

#[test]
fn a_run_is_followed_noted_and_stopped() {
    let machine = Machine::new();
    let release = machine.publish("Painted garden");
    let mut desk = Desk::at(machine.root());
    desk.play(&release, "play", Some("garden"));
    let data = desk.until("ended", |d| d.all_runs().iter().any(|r| !r.is_running()));
    let run = &data.all_runs()[0];
    assert_eq!(run.outcome(), "Finished");
    assert_eq!(run.variant.as_deref(), Some("Painted garden"));
    assert!(run.here && run.sending.is_none());

    let run = run.id.clone();
    desk.engine.send(Intent::ShowLog(Some(run.clone())));
    let data = desk.until("the log", |d| d.log.is_some());
    assert_eq!(data.log.unwrap().1, "look: garden");
    desk.engine
        .send(Intent::SaveNote(run.clone(), "Slower, please.\n".into()));
    desk.until("the note", |d| {
        d.run(&run).is_some_and(|r| r.note == "Slower, please.")
    });

    desk.play(&release, "wait", None);
    let running = |d: &Snapshot| d.all_runs().iter().find(|r| r.is_running()).cloned();
    let data = desk.until("running", |d| running(d).is_some());
    assert!(!data.release(&release).unwrap().can_start());
    let run = running(&data).unwrap().id;
    desk.engine
        .send(Intent::Remove(Where::Here, release.clone()));
    desk.until_told("running");
    desk.engine.send(Intent::Stop(run.clone()));
    let data = desk.until("stopped", |d| d.run(&run).is_some_and(|r| !r.is_running()));
    assert_eq!(data.run(&run).unwrap().outcome(), "Stopped");
    assert_eq!(
        machine.store.run(run.as_str()).unwrap().outcome,
        Outcome::Killed { signal: 15 }
    );
}

#[test]
fn storage_is_explained_and_cleaned() {
    let machine = Machine::new();
    fs::write(
        machine.root().join("policy.toml"),
        "keep_newest = 1\nkeep_days = 0\n",
    )
    .unwrap();
    let old = machine.publish("Softer shadows");
    let new = machine.publish("Painted garden");
    let mut desk = Desk::at(machine.root());
    let data = desk.until("measured", |d| kept(d, &Where::Here).is_some());
    let here = kept(&data, &Where::Here).unwrap();
    assert_eq!((here.items.len(), here.cleanup.releases), (2, 1));
    let item = |release| here.items.iter().find(|i| i.release == release).unwrap();
    assert_eq!(item(old.clone()).why, "Goes with the next cleanup, too old");
    assert_eq!(item(new.clone()).why, "Stays, the newest of its app");
    assert!(data.bytes_here(&old) > 0);

    desk.engine.send(Intent::Clean(Where::Here));
    let data = desk.until("expired", |d| {
        state(d, &old) == Some(State::Expired)
            && kept(d, &Where::Here).is_some_and(|k| k.expired == 1)
    });
    assert_eq!(state(&data, &new), Some(State::Ready));
    desk.until_told("Freed");
}

/// A computer that trusts `lab`, which has one release.
fn linked() -> (Machine, Machine, Linked) {
    let (here, lab) = (Machine::new(), Machine::new());
    let linked = lab.serve("lab");
    (here, lab, linked)
}

#[test]
fn a_release_comes_from_a_server_and_report_and_note_go_back() {
    let (here, lab, linked) = linked();
    let first = there("lab", &lab.publish("Painted garden"));
    let mut desk = Desk::at(here.root());
    desk.engine.send(Intent::AddServer(Box::new(linked)));
    let data = desk.until("available", |d| state(d, &first) == Some(State::Available));
    let release = data.release(&first).unwrap();
    assert!(!release.can_start() && !release.removable());
    assert_eq!(data.servers[0].answer, Some(Ok(())));
    desk.until_told("New from lab: “Painted garden”");

    // Published there while the window is open.
    let second = there("lab", &lab.publish("Softer shadows"));
    desk.until("the second", |d| {
        state(d, &second) == Some(State::Available)
    });
    desk.until_told("New from lab: “Softer shadows”");

    desk.engine.send(Intent::Download(first.clone()));
    let data = desk.until("ready", |d| state(d, &first) == Some(State::Ready));
    assert!(data.release(&first).unwrap().removable());
    assert_eq!(state(&data, &second), Some(State::Available));

    desk.play(&first, "play", Some("flat"));
    let sending = |d: &Snapshot| d.all_runs().first().and_then(|r| r.sending.clone());
    // Nobody has to do anything for the report, and nothing is said about a note.
    let data = desk.until("sent", |d| sending(d) == Some(Sending::Sent));
    let run = data.all_runs()[0].id.clone();
    assert_eq!(data.all_runs()[0].note_sending, None);
    let report = || lab.store.run(run.as_str()).unwrap();
    assert_eq!(
        (report().note, report().release.release),
        (None, first.release.clone())
    );
    // The note follows whenever it is written.
    for note in ["The path reads well.", "The path reads well. Too dark."] {
        desk.engine.send(Intent::SaveNote(run.clone(), note.into()));
        desk.until("the note is sent", |d| {
            let run = d.run(&run).unwrap();
            run.note == note && run.note_sending == Some(Sending::Sent)
        });
        assert_eq!(report().note.as_deref(), Some(note));
    }
    // Characters that turn the text around stay harmless there, and are nobody's business here.
    let odd = "Fine \u{202e}krad oot";
    desk.engine.send(Intent::SaveNote(run.clone(), odd.into()));
    desk.until("the odd note is sent", |d| {
        let run = d.run(&run).unwrap();
        run.note == odd && run.note_sending == Some(Sending::Sent)
    });

    // On the build server the same run is one from somewhere else, with a note to read.
    let mut there = Desk::at(lab.root());
    let data = there.until("received", |d| !d.all_runs().is_empty());
    assert!(data.all_runs()[0].from.is_some() && data.all_runs()[0].note_arrived.is_some());
    assert_eq!(data.all_runs()[0].note, "Fine \u{fffd}krad oot");
    there.engine.send(Intent::SaveNote(run, "Not mine".into()));
    there.until_told("another computer");

    desk.engine.send(Intent::Remove(Where::Here, first.clone()));
    desk.until("available again", |d| {
        state(d, &first) == Some(State::Available)
    });
    desk.engine.send(Intent::ForgetServer(id("lab")));
    let data = desk.until("forgotten", |d| {
        d.servers.is_empty() && titles(d).is_empty()
    });
    assert_eq!(data.all_runs().len(), 1);
}

#[test]
fn nothing_is_lost_when_the_window_closes_or_the_server_is_away() {
    let (here, lab, linked) = linked();
    let release = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("available", |d| {
        state(d, &release) == Some(State::Available)
    });
    desk.engine.send(Intent::Download(release.clone()));
    desk.until("ready", |d| state(d, &release) == Some(State::Ready));
    // As when somebody closes the window while it runs, and has typed a note about it.
    desk.play(&release, "wait", None);
    desk.until("running", |d| d.all_runs().iter().any(|r| r.is_running()));
    desk.engine.stop_all();
    desk.engine.finish();
    assert!(!desk.engine.is_sending());
    let run = lab.store.runs().unwrap().remove(0);
    assert_eq!(run.note, None);
    let save = |note: &str| Intent::SaveNote(run.run.clone(), note.into());
    desk.engine.perform(save("typed before closing"));
    assert!(desk.engine.is_sending());
    desk.engine.finish();
    let note = || lab.store.run(run.run.as_str()).unwrap().note;
    assert_eq!(note().as_deref(), Some("typed before closing"));
    drop(desk);

    // The server is away, and comes back while the window is open, with nothing new to offer.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = port.local_addr().unwrap().to_string();
    drop(port);
    let path = here.root().join("sources/lab.toml");
    let config = fs::read_to_string(&path).unwrap();
    let url = linked.url.as_str().trim_end_matches('/');
    fs::write(&path, config.replace(url, &format!("http://{address}"))).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("away", |d| {
        d.servers
            .first()
            .is_some_and(|s| matches!(s.answer, Some(Err(_))))
    });
    desk.engine.send(save("written while it was away"));
    let data = desk.until("not sent", |d| {
        matches!(
            d.run(&run.run).and_then(|r| r.note_sending.clone()),
            Some(Sending::Failed { .. })
        )
    });
    assert!(data.run(&run.run).unwrap().is_unsent());
    lab.serve_at("lab", &address);
    desk.until("sent", |d| {
        d.run(&run.run)
            .is_some_and(|r| r.note_sending == Some(Sending::Sent))
    });
    assert_eq!(note().as_deref(), Some("written while it was away"));
}

#[test]
fn a_server_that_is_away_or_wrong_is_said_so() {
    let (here, lab, linked) = linked();
    let good = there("lab", &lab.publish("Painted garden"));
    let bad = lab.publish("Softer shadows");
    lab.tamper(&bad);
    let bad = there("lab", &bad);
    here.store.add_source(&linked).unwrap();
    // Nobody listens there.
    let mut gone = linked.clone();
    (gone.name, gone.url) = (id("attic"), "http://127.0.0.1:9".parse().unwrap());
    here.store.add_source(&gone).unwrap();

    let mut desk = Desk::at(here.root());
    let answered = |d: &Snapshot| d.servers.iter().all(|s| s.answer.is_some());
    let data = desk.until("both", |d| answered(d) && d.releases().len() == 2);
    let answer = |name: &str| data.server(&id(name)).unwrap().answer.clone().unwrap();
    assert!(answer("attic").unwrap_err().contains("127.0.0.1:9"));
    assert_eq!(answer("lab"), Ok(()));
    let refused: &Release = data.release(&bad).unwrap();
    assert!(matches!(refused.state, State::Refused { .. }));
    assert!(!refused.stored && !refused.removable() && refused.details.is_none());
    assert_eq!(state(&data, &good), Some(State::Available));

    // A refused one can't be had by asking for it directly either.
    desk.engine.send(Intent::Download(bad.clone()));
    desk.until("the reason", |d| {
        d.release(&bad).is_some_and(|r| r.problem.is_some())
    });
}

#[test]
fn a_server_is_a_second_place_to_keep_things() {
    let (here, lab, linked) = linked();
    let old = there("lab", &lab.publish("Softer shadows"));
    let new = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    let at = Where::Server(id("lab"));
    desk.until("synced", |d| d.releases().len() == 2);
    desk.engine.send(Intent::Measure);
    let data = desk.until("measured", |d| kept(d, &at).is_some());
    assert_eq!(data.storage.len(), 2);
    let titles: Vec<_> = kept(&data, &at).unwrap().items.iter().collect();
    assert!(
        titles
            .iter()
            .any(|i| i.title == "Painted garden" && i.changeable)
    );

    desk.engine.send(Intent::Pin(at.clone(), new.clone(), true));
    desk.until("pinned there", |d| {
        kept(d, &at).is_some_and(|k| k.items.iter().any(|i| i.pinned))
    });
    let local = |r: &rampe_core::store::ReleaseRef| there(Store::LOCAL, r);
    assert!(lab.store.is_pinned(&local(&new)) && !here.store.is_pinned(&new));

    desk.engine.send(Intent::Remove(at.clone(), new.clone()));
    desk.until_told("pinned");
    desk.engine.send(Intent::Remove(at.clone(), old.clone()));
    desk.until("removed there, so also here", |d| {
        d.release(&old).is_none() && kept(d, &at).is_some_and(|k| k.items.len() == 1)
    });
    desk.engine.send(Intent::Clean(at));
    desk.until_told("on lab");
}

#[test]
fn why_a_store_stays_too_large_is_said() {
    let (here, lab, linked) = linked();
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("synced", |d| d.servers.iter().any(|s| s.answer.is_some()));
    for (at, machine) in [(Where::Here, &here), (Where::Server(id("lab")), &lab)] {
        let old = machine.publish("Softer shadows");
        machine.publish("Painted garden");
        machine.publish_with("Rain", &Target::current().to_string(), &[7; 900_000]);
        fs::write(machine.root().join("policy.toml"), "max_total_mb = 0\n").unwrap();
        desk.engine.send(Intent::Measure);
        let data = desk.until("over its limit", |d| {
            kept(d, &at).is_some_and(|k| k.cleanup.over.is_some() && k.items.len() == 3)
        });
        let cleanup = &kept(&data, &at).unwrap().cleanup;
        assert!(cleanup.over.unwrap().newest > 0 && cleanup.releases > 0);
        let text = cleanup.explain();
        assert!(text.contains("After that the store is"), "{text}");
        assert!(text.contains("are the newest of their app"), "{text}");

        // As a newer Rampe would write it.
        let local = there(Store::LOCAL, &old);
        let record = machine.root().join("releases/local");
        let record = record.join(old.app.as_str()).join(old.release.as_str());
        let record = record.join("release.json");
        let text = fs::read_to_string(&record).unwrap();
        let mut newer: serde_json::Value = serde_json::from_str(&text).unwrap();
        newer["format"] = 99.into();
        let part = record.with_extension("part");
        fs::write(&part, newer.to_string()).unwrap();
        fs::rename(&part, &record).unwrap();
        desk.engine.send(Intent::Measure);
        let data = desk.until("blocked", |d| {
            kept(d, &at).is_some_and(|k| !k.cleanup.blocked_by.is_empty())
        });
        let found = kept(&data, &at).unwrap();
        assert!(found.cleanup.is_empty() && found.items.iter().all(|i| i.keep));
        let text = found.cleanup.explain();
        assert!(text.contains(&format!("the record of {local}")), "{text}");
        assert!(text.contains("remove it in Storage"), "{text}");
        // It is the first one, and can be removed there.
        let first = &found.items[0];
        assert!(first.release.release == old.release && first.changeable);
        assert!(first.why.contains("can't be read"), "{}", first.why);
        let first = first.release.clone();
        desk.engine.send(Intent::Remove(at.clone(), first));
        desk.until("unblocked", |d| {
            kept(d, &at).is_some_and(|k| k.cleanup.blocked_by.is_empty() && k.items.len() == 2)
        });
    }
}

#[test]
fn a_policy_is_changed_one_field_at_a_time() {
    let (here, lab) = (Machine::new(), Machine::new());
    here.store.add_source(&lab.serve_open("lab")).unwrap();
    let mut desk = Desk::at(here.root());
    let places = [(Where::Here, &here), (Where::Server(id("lab")), &lab)];
    desk.until("synced", |d| d.servers.iter().any(|s| s.answer.is_some()));
    for (at, machine) in places {
        // Somebody else changed something since this window looked.
        machine
            .store
            .change_settings(|old| Ok(PolicyChange::KeepDays(3).applied_to(old)))
            .unwrap();
        // Pressed quickly, they still happen in this order.
        let changes = (1..=9).map(PolicyChange::KeepNewest);
        for change in changes.chain([PolicyChange::Automatic(true)]) {
            desk.engine.send(Intent::ChangePolicy(at.clone(), change));
        }
        desk.until("saved", |d| {
            let place = d.storage.iter().find(|p| p.at == at);
            place.is_some_and(|p| p.saving == Some(Saving::Saved))
                && kept(d, &at).is_some_and(|k| k.settings.automatic)
        });
        let settings = Settings::read(&machine.store).unwrap();
        assert_eq!(
            (settings.policy.keep_newest, settings.policy.keep_days),
            (9, 3)
        );
        assert!(settings.automatic);
    }
}

#[test]
fn a_policy_that_cannot_be_changed_is_said_so() {
    let (here, _lab, linked) = linked();
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("synced", |d| d.servers.iter().any(|s| s.answer.is_some()));
    let at = Where::Server(id("lab"));
    let change = PolicyChange::KeepNewest(1);
    desk.engine.send(Intent::ChangePolicy(at.clone(), change));
    let data = desk.until("refused", |d| {
        let place = d.storage.iter().find(|p| p.at == at);
        place.is_some_and(|p| matches!(p.saving, Some(Saving::Failed(_)))) && kept(d, &at).is_some()
    });
    let kept = kept(&data, &at).unwrap();
    assert_eq!(kept.changing, Changing::NotAllowed);
    assert_eq!(kept.settings, Settings::default());
    assert!(!desk.engine.is_sending());
}

#[test]
fn a_server_in_use_keeps_its_name_and_its_trust() {
    let (here, lab, linked) = linked();
    let release = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("synced", |d| d.releases().len() == 1);
    desk.engine.send(Intent::Download(release.clone()));
    desk.until("ready", |d| state(d, &release) == Some(State::Ready));
    desk.play(&release, "wait", None);
    let data = desk.until("running", |d| d.all_runs().iter().any(|r| r.is_running()));
    let rename = Intent::RenameServer(id("lab"), id("workshop"));
    desk.engine.send(rename.clone());
    desk.until_told("can't be renamed now");
    desk.engine.send(Intent::ForgetServer(id("lab")));
    desk.until_told("running");
    assert_eq!(here.store.sources().unwrap()[0].name, id("lab"));

    desk.engine
        .send(Intent::Stop(data.all_runs()[0].id.clone()));
    let sent = |d: &Snapshot| d.all_runs()[0].sending == Some(Sending::Sent);
    desk.until("sent", sent);
    desk.engine.send(rename);
    let new = there("workshop", &release);
    let data = desk.until("renamed", |d| state(d, &new) == Some(State::Ready));
    // The run is still one of this release, and its note still finds the way.
    assert_eq!(data.all_runs()[0].release, new);
    let run = data.all_runs()[0].id.clone();
    desk.engine
        .send(Intent::SaveNote(run.clone(), "Softer.".into()));
    desk.until("the note", |d| {
        d.run(&run).unwrap().note_sending == Some(Sending::Sent)
    });
    assert_eq!(
        lab.store.run(run.as_str()).unwrap().note.as_deref(),
        Some("Softer.")
    );
}

#[test]
fn another_server_with_the_old_name_is_not_mixed_up() {
    let (here, first, linked) = linked();
    let second = Machine::new();
    let old = first.publish("Painted garden");
    let theirs = there("lab", &second.publish("Softer shadows"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.engine.send(Intent::Measure);
    desk.until("synced", |d| state(d, &there("lab", &old)).is_some());
    // The question to the first one is open now. All of this is done in this order.
    std::thread::sleep(Duration::from_secs(1));
    let new = second.serve("lab");
    for intent in [
        Intent::RenameServer(id("lab"), id("attic")),
        Intent::AddServer(Box::new(new.clone())),
    ] {
        desk.engine.send(intent);
    }
    desk.until("both", |d| {
        state(d, &theirs).is_some() && state(d, &there("attic", &old)).is_some()
    });
    let newer = there("attic", &first.publish("Taller trees"));
    desk.until("the newer one", |d| state(d, &newer).is_some());
    std::thread::sleep(Duration::from_secs(2));
    let look = PolicyChange::KeepNewest(9);
    desk.engine.send(Intent::ChangePolicy(Where::Here, look));
    let data = desk.until("some time later", |d| {
        assert!(state(d, &theirs).is_some(), "{:#?}", d.releases());
        assert_eq!(titles(d).len(), 3);
        d.storage[0].saving == Some(Saving::Saved)
    });
    let addresses: Vec<_> = data.servers.iter().map(|s| s.url.clone()).collect();
    assert_eq!(addresses, [linked.url.to_string(), new.url.to_string()]);
    assert!(data.servers.iter().all(|s| s.answer == Some(Ok(()))));

    // Nor by a removal, in which the name comes back at once.
    desk.engine.send(Intent::ForgetServer(id("attic")));
    desk.engine
        .send(Intent::RenameServer(id("lab"), id("attic")));
    let theirs = there("attic", &theirs);
    desk.until("the other one", |d| {
        d.servers.len() == 1 && state(d, &theirs).is_some() && titles(d).len() == 1
    });
    first.publish("Longer shade");
    let newest = there("attic", &second.publish("Longer days"));
    desk.until("theirs", |d| state(d, &newest).is_some());
    let refused = here.store.trusted(&id("attic")).unwrap();
    assert!(refused.releases().unwrap().refused.is_empty());
}

#[test]
fn quick_changes_end_with_the_last_one() {
    let (here, lab, linked) = linked();
    let release = there("lab", &lab.publish("Painted garden"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::at(here.root());
    desk.until("synced", |d| state(d, &release).is_some());
    use Preparation::{All, Newest, Nothing};
    for (last, reports) in [(All, true), (Newest, false), (Nothing, true)] {
        for what in [Nothing, All, Newest, All, Nothing, last] {
            let app = release.app.clone();
            desk.engine.send(Intent::Prepare(id("lab"), app, what));
            desk.engine.send(Intent::PrepareNewApps(id("lab"), what));
        }
        for on in [!reports, reports, !reports, reports] {
            desk.engine.send(Intent::SetReports(id("lab"), on));
        }
        assert!(desk.engine.is_sending(), "a window that closes waits");
        desk.engine.finish();
        let source = here.store.source(&id("lab")).unwrap();
        assert_eq!(source.preparing.of(&release.app), last);
        assert_eq!((source.preparing.new_apps, source.reports), (last, reports));
    }
    desk.engine
        .send(Intent::Prepare(id("lab"), id("clock"), All));
    desk.until_told("That wasn't saved. “lab” has no app “clock”");
}

#[test]
fn what_a_server_kept_stays_when_it_cant_be_reached() {
    let (here, lab, _) = linked();
    lab.publish("Painted garden");
    let linked = lab.serve_open("lab");
    let away = Arc::new(AtomicBool::new(false));
    let front = {
        let away = away.clone();
        Front::start(address(&linked), Duration::ZERO, move |_| {
            away.load(Ordering::SeqCst)
                .then_some("503 Service Unavailable")
        })
    };
    here.store.add_source(&linked).unwrap();
    change_source(&here, &linked, &format!("http://{}", front.address), true);
    let mut desk = Desk::at(here.root());
    let at = Where::Server(id("lab"));
    desk.engine.send(Intent::Measure);
    desk.until("measured", |d| kept(d, &at).is_some());
    let place = |d: &Snapshot| d.storage.iter().find(|p| p.at == at).cloned();
    away.store(true, Ordering::SeqCst);
    let change = PolicyChange::KeepNewest(3);
    desk.engine.send(Intent::ChangePolicy(at.clone(), change));
    let data = desk.until("not saved", |d| {
        place(d)
            .is_some_and(|p| matches!(p.saving, Some(Saving::Failed(_))) && p.outdated.is_some())
    });
    let settings = kept(&data, &at).unwrap().settings;
    assert_eq!(settings, Settings::default());
    away.store(false, Ordering::SeqCst);
    desk.engine.send(Intent::ChangePolicy(at.clone(), change));
    desk.until("saved", |d| {
        place(d).is_some_and(|p| p.saving == Some(Saving::Saved) && p.outdated.is_none())
            && kept(d, &at).is_some_and(|k| k.settings.policy.keep_newest == 3)
    });
}

/// Says that `lab` is somewhere else from now on, and whether it gets reports.
fn change_source(here: &Machine, linked: &Linked, url: &str, reports: bool) {
    let config = format!(
        "url = \"{url}\"\nkeys = [\"{}\"]\nreports = {reports}\n",
        linked.keys[0]
    );
    fs::write(here.root().join("sources/lab.toml"), config).unwrap();
}

/// A computer with `count` runs of a release of `lab`, none of them reported yet.
fn with_runs(count: usize) -> (Machine, Machine, Linked, Vec<Id>) {
    let (here, lab, linked) = linked();
    lab.publish("Painted garden");
    here.store.add_source(&linked).unwrap();
    rampe_core::sync::sync(&here.store, &linked).unwrap();
    change_source(&here, &linked, "http://127.0.0.1:9", true);
    let release = here.store.trusted(&id("lab")).unwrap();
    let release = release.releases().unwrap().releases.remove(0);
    let build = || {
        let build = here
            .store
            .prepare(&linked.online(), &release, &Target::current());
        build.unwrap()
    };
    let runs = (0..count).map(|_| {
        let running = rampe_core::run::start(&here.store, build(), Default::default(), None);
        let ended = running.unwrap().wait(&AtomicBool::new(false)).unwrap();
        ended.run
    });
    let runs = runs.collect();
    (here, lab, linked, runs)
}

/// The window can't add or show such a source yet. What it has is there like everything else.
#[test]
fn releases_from_github_are_there_and_start() {
    let [here, there] = [Machine::new(), Machine::new()];
    let github = github::GitHub::start();
    let give = |title| {
        let name = there.publish(title);
        let source = there.store.trusted(&name.source).unwrap();
        let release = source.release(&name.app, &name.release).unwrap();
        let dir = there.dir.path().join(name.release.as_str());
        there.store.export(&release, &dir).unwrap();
        github.publish_dir(&rampe_core::github::tag(&name.app, &name.release), &dir);
        common::there("apps", &name)
    };
    let release = give("Painted garden");
    let linked = LinkedRepository {
        api: github.url().parse().unwrap(),
        ..LinkedRepository::new(
            id("apps"),
            github::REPOSITORY.parse().unwrap(),
            vec![there.store.public_key().unwrap()],
        )
    };
    here.store.add_repository(&linked).unwrap();
    rampe_core::sync::sync(&here.store, &linked).unwrap();

    let mut desk = Desk::at(here.root());
    let data = desk.until("the release", |d| d.release(&release).is_some());
    assert_eq!(state(&data, &release), Some(State::Available));
    assert!(data.servers.is_empty());
    assert_eq!(data.storage.len(), 1);
    desk.engine.send(Intent::Download(release.clone()));
    desk.until("ready", |d| state(d, &release) == Some(State::Ready));
    desk.play(&release, "play", None);
    let data = desk.until("ended", |d| d.all_runs().iter().any(|r| !r.is_running()));
    let run = &data.all_runs()[0];
    assert!(run.sending.is_none() && !run.reports);
    // Its files go, and it is still on offer.
    github.asked();
    let remove = Intent::Remove(Where::Here, release.clone());
    desk.engine.send(remove);
    desk.until("available again", |d| {
        state(d, &release) == Some(State::Available)
    });
    // GitHub counts each question. The window itself asks only for the list.
    let asked = github.asked();
    let is_for_files = |path: &str| path.contains("/assets/") || path.contains("/tags/");
    assert!(!asked.iter().any(|a| is_for_files(&a.path)), "{asked:?}");

    // One that can't be read is no reason to show nothing.
    fs::write(here.root().join("github/broken.toml"), "?").unwrap();
    here.publish("Mine");
    desk.until("both", |d| d.releases().len() == 2);
}

fn address(linked: &Linked) -> std::net::SocketAddr {
    let url = linked.url.as_str().trim_end_matches('/');
    url.trim_start_matches("http://").parse().unwrap()
}

#[test]
fn a_build_server_gets_one_thing_at_a_time() {
    let (here, lab, linked, runs) = with_runs(4);
    let bad = runs[1].to_string();
    let front = Front::start(address(&linked), Duration::from_millis(150), move |line| {
        line.contains(&bad).then_some("500 Internal Server Error")
    });
    change_source(&here, &linked, &format!("http://{}", front.address), true);
    let mut desk = Desk::at(here.root());
    // All of it wants to go at once: what is left from earlier, and what is written now.
    for run in &runs {
        let note = format!("about {run}");
        desk.engine.send(Intent::SaveNote(run.clone(), note));
    }
    let data = desk.until("all but one are sent", |d| {
        let run = |run| d.run(run).unwrap();
        let sent = |r: &rampe_ui::model::Run| {
            (&r.sending, &r.note_sending) == (&Some(Sending::Sent), &Some(Sending::Sent))
        };
        let good = [0, 2, 3].map(|at| sent(run(&runs[at])));
        let failed = matches!(run(&runs[1]).sending, Some(Sending::Failed { .. }));
        good == [true; 3] && failed
    });
    assert!(data.run(&runs[1]).unwrap().is_unsent());
    assert_eq!(front.most_at_once(), 1);
    assert_eq!(lab.store.runs().unwrap().len(), 3);
    for at in [0, 2, 3] {
        let there = lab.store.run(runs[at].as_str()).unwrap();
        assert_eq!(there.note, Some(format!("about {}", runs[at])));
    }
}

#[test]
fn notes_go_when_the_server_was_updated() {
    let (here, lab, linked, runs) = with_runs(1);
    let run = &runs[0];
    let (old, away) = (
        Arc::new(AtomicBool::new(true)),
        Arc::new(AtomicBool::new(false)),
    );
    let front = {
        let (old, away) = (old.clone(), away.clone());
        Front::start(address(&linked), Duration::ZERO, move |line| {
            if away.load(Ordering::SeqCst) {
                return Some("503 Service Unavailable");
            }
            (line.contains("/note ") && old.load(Ordering::SeqCst)).then_some(TOO_OLD)
        })
    };
    change_source(&here, &linked, &format!("http://{}", front.address), true);
    let mut desk = Desk::at(here.root());
    let state = |d: &Snapshot| d.run(run).and_then(|r| r.note_sending.clone());
    let too_old = |d: &Snapshot| matches!(state(d), Some(Sending::ServerTooOld { .. }));
    let there = || lab.store.run(run.as_str()).unwrap().note;
    let save = |note: &str| Intent::SaveNote(run.clone(), note.into());
    desk.until("reported", |d| {
        d.run(run).is_some_and(|r| r.sending == Some(Sending::Sent))
    });
    desk.engine.send(save("too dark"));
    let data = desk.until("too old", too_old);
    let noted = data.run(run).unwrap();
    assert!(noted.is_unsent() && noted.note_state(false).contains("updated"));
    drop(desk);

    // Updated while no window was open.
    old.store(false, Ordering::SeqCst);
    let mut desk = Desk::at(here.root());
    desk.until("sent", |d| state(d) == Some(Sending::Sent));
    assert_eq!(there().as_deref(), Some("too dark"));

    // Updated while one is open, which it notices because the server is away for that.
    old.store(true, Ordering::SeqCst);
    desk.engine.send(save("too bright"));
    desk.until("too old again", too_old);
    drop(desk);
    away.store(true, Ordering::SeqCst);
    let mut desk = Desk::at(here.root());
    desk.until("away", |d| {
        d.servers.iter().any(|s| matches!(s.answer, Some(Err(_))))
    });
    old.store(false, Ordering::SeqCst);
    away.store(false, Ordering::SeqCst);
    desk.until("sent as well", |d| state(d) == Some(Sending::Sent));
    assert_eq!(there().as_deref(), Some("too bright"));
}

#[test]
fn nothing_is_counted_as_unsent_that_stays_here() {
    let (here, _lab, linked, runs) = with_runs(2);
    here.store.set_note(&runs[0], "too dark").unwrap();
    let mut desk = Desk::at(here.root());
    let unsent = |d: &Snapshot| d.all_runs().iter().filter(|r| r.is_unsent()).count();
    desk.until("both wait", |d| d.all_runs().len() == 2 && unsent(d) == 2);
    // Edited by hand while the window is open.
    change_source(&here, &linked, "http://127.0.0.1:9", false);
    let data = desk.until("nothing waits", |d| {
        d.all_runs().len() == 2 && unsent(d) == 0
    });
    let state = data.run(&runs[0]).unwrap().note_state(false);
    assert!(!state.contains("goes to"), "{state}");
    change_source(&here, &linked, "http://127.0.0.1:9", true);
    desk.until("both wait again", |d| unsent(d) == 2);
    desk.engine.send(Intent::ForgetServer(id("lab")));
    desk.until("the server is gone", |d| {
        d.servers.is_empty() && d.all_runs().len() == 2 && unsent(d) == 0
    });
}

/// So that nobody has to wait for a test.
fn quick() -> Pace {
    Pace {
        calm: Duration::from_millis(50),
        rest: Duration::from_millis(400),
        look: Duration::from_millis(100),
        care: Care {
            margin: NO_MARGIN,
            ..Care::default()
        },
        ..Pace::default()
    }
}

/// The disk that runs these tests may be as full as it likes.
const NO_MARGIN: Margin = Margin {
    bytes: 0,
    percent: 0,
};

fn ahead(data: &Snapshot, release: &ReleaseRef) -> Option<Ahead> {
    data.release(release).and_then(|r| r.ahead.clone())
}

/// Doesn't get smaller when it is packed.
fn noise(bytes: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let next = |_| {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (state >> 33) as u8
    };
    (0..bytes).map(next).collect()
}

/// A computer that prepares the newest releases of `lab`, which is behind a front.
fn behind_front(
    answer: impl Fn(&str) -> Option<&'static str> + Send + Sync + 'static,
) -> (Machine, Machine, Front) {
    let (here, lab, linked) = linked();
    let front = Front::start(address(&linked), Duration::ZERO, answer);
    let mut linked = Linked {
        url: format!("http://{}", front.address).parse().unwrap(),
        ..linked
    };
    linked.preparing.new_apps = Preparation::Newest;
    here.store.add_source(&linked).unwrap();
    (here, lab, front)
}

#[test]
fn a_release_is_prepared_by_itself_and_not_started() {
    let (here, lab, linked) = linked();
    let old = there("lab", &lab.publish("Softer shadows"));
    here.store.add_source(&linked).unwrap();
    let mut desk = Desk::with(here.root(), quick());
    desk.until("offered", |d| state(d, &old) == Some(State::Available));
    desk.engine
        .send(Intent::PrepareNewApps(id("lab"), Preparation::All));
    desk.engine
        .send(Intent::Prepare(id("lab"), id("court"), Preparation::Newest));
    desk.until("the newest", |d| ahead(d, &old) == Some(Ahead::Done));

    let new = there("lab", &lab.publish("Painted garden"));
    let data = desk.until("prepared", |d| ahead(d, &new) == Some(Ahead::Done));
    let release = data.release(&new).unwrap();
    assert!(release.can_start() && release.activity.is_none());
    assert_eq!(release.quietly().as_deref(), Some("prepared"));
    // All of it, so that a press on Play starts it at once.
    let trusted = here.store.trusted(&id("lab")).unwrap();
    let there = trusted.release(&new.app, &new.release).unwrap();
    assert!(here.store.is_unpacked(&there, &Target::current()));
    std::thread::sleep(Duration::from_millis(500));
    assert!(here.store.runs().unwrap().is_empty());
    // It is said that there is something new, and nothing about what happens by itself.
    assert!(desk.told.iter().all(|n| n.text.starts_with("New from lab")));

    // Once somebody has started it, that is of no interest any more.
    desk.play(&new, "play", None);
    let data = desk.until("played", |d| d.all_runs().iter().any(|r| !r.is_running()));
    assert_eq!(ahead(&data, &new), None);

    // What somebody removes stays away.
    desk.engine.send(Intent::Remove(Where::Here, new.clone()));
    desk.until("removed", |d| state(d, &new) == Some(State::Available));
    std::thread::sleep(Duration::from_millis(500));
    assert!(here.store.was_removed(&new));
    let state = here.store.state(&there, &Target::current());
    assert_eq!(state, rampe_core::store::State::Available);
}

#[test]
fn preparing_gives_way_and_goes_on_later() {
    let (here, lab, front) = behind_front(|_| None);
    let target = Target::current();
    let small = lab.publish_with("Small", target.as_str(), b"small");
    let small = there("lab", &ReleaseRef::from(&small));
    let mut desk = Desk::with(here.root(), quick());
    desk.until("the first", |d| ahead(d, &small) == Some(Ahead::Done));

    front.slow_down(true);
    let large = lab.publish_with("Large", target.as_str(), &noise(3_000_000, 1));
    let sha = large.record().payloads[0].sha256.to_string();
    let large = there("lab", &ReleaseRef::from(&large));
    let some = |d: &Snapshot| matches!(ahead(d, &large), Some(Ahead::Now { have, .. }) if have > 0);
    let data = desk.until("on its way", some);
    // It waits for a press like any other that isn't here.
    assert_eq!(state(&data, &large), Some(State::Available));

    // Playing something else stops it for as long as that takes.
    desk.play(&small, "wait", None);
    let running = |d: &Snapshot| d.all_runs().iter().find(|r| r.is_running()).cloned();
    let data = desk.until("it gave way", |d| {
        running(d).is_some() && ahead(d, &large).is_none()
    });
    let asked = front.asked(&sha);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(front.asked(&sha), asked);
    let partial = here.root().join("partial").join(&sha);
    assert!(partial.metadata().unwrap().len() > 0);
    desk.engine.send(Intent::Stop(running(&data).unwrap().id));
    desk.until("it goes on", some);

    // A press on Download takes it over, with what is there.
    let had = partial.metadata().unwrap().len();
    front.slow_down(false);
    desk.engine.send(Intent::Download(large.clone()));
    let data = desk.until("downloaded", |d| state(d, &large) == Some(State::Ready));
    assert!(had > 0 && data.release(&large).unwrap().problem.is_none());
    assert_eq!(ahead(&data, &large), None);
    assert!(front.asked(&sha) >= asked + 2);
}

#[test]
fn what_somebody_stopped_stays_stopped() {
    let (here, lab, front) = behind_front(|_| None);
    let target = Target::current();
    let first = lab.publish_with("First", target.as_str(), b"first");
    let first = there("lab", &ReleaseRef::from(&first));
    let mut desk = Desk::with(here.root(), quick());
    desk.until("the first", |d| ahead(d, &first) == Some(Ahead::Done));

    front.slow_down(true);
    let large = lab.publish_with("Large", target.as_str(), &noise(3_000_000, 3));
    let sha = large.record().payloads[0].sha256.to_string();
    let mut large = there("lab", &ReleaseRef::from(&large));
    let loads = |d: &Snapshot, r: &ReleaseRef| matches!(state(d, r), Some(State::Downloading { have, .. }) if have > 0);
    let stopped = |d: &Snapshot, r: &ReleaseRef| {
        state(d, r) == Some(State::Available) && ahead(d, r) == Some(Ahead::Stopped)
    };
    desk.until("there", |d| state(d, &large).is_some());
    desk.engine.send(Intent::Download(large.clone()));
    desk.until("downloading", |d| loads(d, &large));
    desk.engine.send(Intent::StopDownload(large.clone()));
    let data = desk.until("stopped", |d| stopped(d, &large));
    let words = data.release(&large).unwrap().explain();
    assert!(words.contains("You stopped its download"), "{words}");
    let asked = front.asked(&sha);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(front.asked(&sha), asked);

    // Neither something new nor another name changes that.
    let small = lab.publish_with("Small", target.as_str(), b"small");
    let small = there("lab", &ReleaseRef::from(&small));
    desk.until("another", |d| ahead(d, &small) == Some(Ahead::Done));
    let new = id("workshop");
    desk.engine
        .send(Intent::RenameServer(id("lab"), new.clone()));
    desk.until_told("is called workshop now");
    large.source = new.clone();
    desk.engine
        .send(Intent::Prepare(new, large.app.clone(), Preparation::All));
    desk.until("the same", |d| stopped(d, &large));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(front.asked(&sha), asked);

    // Until somebody asks for it again.
    desk.engine.send(Intent::Download(large.clone()));
    desk.until("downloading again", |d| loads(d, &large));
    desk.engine.send(Intent::StopDownload(large.clone()));
    desk.until("stopped again", |d| stopped(d, &large));
    front.slow_down(false);
    drop(desk);
    // Or opens the window again.
    let mut desk = Desk::with(here.root(), quick());
    desk.until("prepared", |d| ahead(d, &large) == Some(Ahead::Done));
}

#[test]
fn preparing_waits_for_free_space_and_a_person_does_not() {
    let (here, lab, front) = behind_front(|_| None);
    let release = there("lab", &lab.publish("Painted garden"));
    // No disk has all of itself free.
    let margin = Margin {
        bytes: u64::MAX,
        percent: 100,
    };
    let care = Care {
        margin,
        ..quick().care
    };
    let mut desk = Desk::with(here.root(), Pace { care, ..quick() });
    let data = desk.until("waiting", |d| ahead(d, &release) == Some(Ahead::DiskFull));
    let words = data.release(&release).unwrap().explain();
    assert!(words.contains("too little free space"), "{words}");
    assert!(desk.told.iter().all(|n| !n.bad), "{:?}", desk.told);
    assert_eq!(front.asked("/v1/blobs/"), 0);

    desk.engine.send(Intent::Download(release.clone()));
    desk.until_told("are free on this computer");
    desk.until("downloaded", |d| state(d, &release) == Some(State::Ready));
}

#[test]
fn a_source_is_renamed_while_something_of_it_is_prepared() {
    let (here, lab, front) = behind_front(|_| None);
    front.slow_down(true);
    let target = Target::current();
    let large = lab.publish_with("Large", target.as_str(), &noise(3_000_000, 2));
    let large = there("lab", &ReleaseRef::from(&large));
    let mut desk = Desk::with(here.root(), quick());
    let now = |d: &Snapshot, r: &ReleaseRef| matches!(ahead(d, r), Some(Ahead::Now { .. }));
    desk.until("on its way", |d| now(d, &large));
    let new = id("workshop");
    desk.engine
        .send(Intent::RenameServer(id("lab"), new.clone()));
    desk.until_told("is called workshop now");
    let renamed = ReleaseRef {
        source: new.clone(),
        ..large
    };
    desk.until("it goes on", |d| now(d, &renamed));
    desk.engine
        .send(Intent::PrepareNewApps(new.clone(), Preparation::Newest));
    desk.engine.send(Intent::Prepare(
        new.clone(),
        renamed.app.clone(),
        Preparation::Nothing,
    ));
    desk.until("somebody changed their mind", |d| {
        ahead(d, &renamed).is_none()
    });
    desk.engine.send(Intent::ForgetServer(new));
    desk.until("forgotten", |d| {
        d.servers.is_empty() && d.releases().is_empty()
    });
}

#[test]
fn a_failed_preparation_is_tried_again_with_a_growing_pause() {
    let works = Arc::new(AtomicBool::new(false));
    let answer = works.clone();
    let (here, lab, front) = behind_front(move |line| {
        let refuse = line.contains("/v1/blobs/") && !answer.load(Ordering::SeqCst);
        refuse.then_some("500 Internal Server Error")
    });
    let release = there("lab", &lab.publish("Painted garden"));
    let mut desk = Desk::with(here.root(), quick());
    let data = desk.until("failed", |d| {
        matches!(ahead(d, &release), Some(Ahead::Failed(_)))
    });
    // It is said where the release is, and nowhere else.
    let failed = data.release(&release).unwrap();
    assert!(failed.problem.is_none() && failed.explain().contains("tried again later"));
    // After 0.4, 0.8 and 1.6 seconds, and what looking takes.
    std::thread::sleep(Duration::from_secs(4));
    let asked = front.asked("/v1/blobs/");
    assert!((2..=4).contains(&asked), "{asked}");
    works.store(true, Ordering::SeqCst);
    desk.until("prepared", |d| ahead(d, &release) == Some(Ahead::Done));
    assert!(desk.told.iter().all(|n| !n.bad), "{:?}", desk.told);
}

/// As if somebody had last fetched or run it two days ago.
fn set_unused(here: &Machine, release: &ReleaseRef) {
    let dir = here.root().join("releases").join(release.source.as_str());
    let dir = dir.join(release.app.as_str());
    let lease = dir.join(release.release.as_str()).join("lease");
    let file = fs::File::options().append(true).open(lease).unwrap();
    let then = std::time::SystemTime::now() - Duration::from_secs(2 * 86_400);
    file.set_modified(then).unwrap();
}

/// Doesn't wait after a change of the policy.
fn hasty() -> Pace {
    let cleanup = rampe_core::cleanup::Pace {
        settle: Duration::ZERO,
        ..quick().care.cleanup
    };
    let care = Care {
        cleanup,
        ..quick().care
    };
    Pace { care, ..quick() }
}

#[test]
fn the_window_cleans_up_by_itself() {
    let (here, lab, mut linked) = linked();
    linked.preparing.new_apps = Preparation::Newest;
    here.store.add_source(&linked).unwrap();
    let old = there("lab", &lab.publish("Softer shadows"));
    let mut desk = Desk::with(here.root(), hasty());
    desk.until("the first", |d| ahead(d, &old) == Some(Ahead::Done));
    let policy = here.root().join("policy.toml");
    fs::write(&policy, "keep_newest = 1\nkeep_days = 0\n").unwrap();
    let new = there("lab", &lab.publish("Painted garden"));
    desk.until("the second", |d| ahead(d, &new) == Some(Ahead::Done));
    set_unused(&here, &old);
    std::thread::sleep(Duration::from_millis(500));
    // Off.
    assert!(here.store.last_cleanup().is_none());

    // Something that runs stays.
    desk.play(&old, "wait", None);
    let running = |d: &Snapshot| d.all_runs().iter().find(|r| r.is_running()).cloned();
    let data = desk.until("running", |d| running(d).is_some());
    let on = PolicyChange::Automatic(true);
    desk.engine.send(Intent::ChangePolicy(Where::Here, on));
    let last = |d: &Snapshot| kept(d, &Where::Here).and_then(|k| k.last_cleanup.clone());
    let first = desk.until("cleaned at once", |d| last(d).is_some());
    let first = last(&first).unwrap();
    assert!(first.automatic && first.expired == 0);
    desk.engine.send(Intent::Stop(running(&data).unwrap().id));
    desk.until("ended", |d| running(d).is_none());
    set_unused(&here, &old);

    // Something new comes, and that is when the old one goes.
    let newest = there("lab", &lab.publish("Night lights"));
    let data = desk.until("cleaned again", |d| {
        last(d).is_some_and(|l| l.expired > 0) && state(d, &newest) == Some(State::Ready)
    });
    assert_eq!(state(&data, &old), Some(State::Available));
    assert!(desk.told.iter().all(|n| n.text.starts_with("New from lab")));
}

#[test]
fn a_full_store_makes_room_before_the_newest_comes() {
    let (here, lab, mut linked) = linked();
    linked.preparing.new_apps = Preparation::All;
    here.store.add_source(&linked).unwrap();
    let policy = "keep_newest = 9\nmax_total_mb = 3\nautomatic = true\n";
    fs::write(here.root().join("policy.toml"), policy).unwrap();
    // 0.6 MB each, and as much again when it is unpacked.
    let publish = |title: &str, seed: u64| {
        let release = lab.publish_with(title, Target::current().as_str(), &noise(600_000, seed));
        there("lab", &ReleaseRef::from(&release))
    };
    let mut desk = Desk::with(here.root(), hasty());
    let mut old = Vec::new();
    for (seed, title) in ["One", "Two", "Three"].into_iter().enumerate() {
        old.push(publish(title, 1 + seed as u64));
        desk.until(title, |d| ahead(d, &old[seed]) == Some(Ahead::Done));
    }
    // Nobody has wanted any of them, so the oldest made room at once.
    let data = desk.until("the oldest went", |d| {
        ahead(d, &old[0]) == Some(Ahead::NoRoom)
    });
    assert_eq!(state(&data, &old[1]), Some(State::Ready));
    // The others are played today, and stay for a day.
    for (played, release) in old[1..].iter().enumerate() {
        desk.play(release, "play", None);
        desk.until("played", |d| {
            d.all_runs().iter().filter(|r| !r.is_running()).count() > played
        });
    }
    let new = publish("Four", 4);
    desk.until("no room", |d| ahead(d, &new) == Some(Ahead::NoRoom));
    old[1..]
        .iter()
        .for_each(|release| set_unused(&here, release));
    fs::write(here.root().join("policy.toml"), policy).unwrap();
    desk.until("room", |d| ahead(d, &new) == Some(Ahead::Done));
    let data = desk.until("the next went", |d| {
        ahead(d, &old[1]) == Some(Ahead::NoRoom)
    });
    assert_eq!(state(&data, &old[2]), Some(State::Ready));
    assert!(here.store.last_cleanup().unwrap().automatic);
}
