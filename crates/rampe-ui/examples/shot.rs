//! Draws the window offscreen: `shot STORE SERVED DIRECTORY`. No display server, only Vulkan or
//! Metal. `scripts/shot` prepares the two stores. The second one is served on loopback, and what
//! the first one shows of it went through the real build server and client.

#[path = "scenes/branches.rs"]
mod branches;
#[path = "scenes/projects.rs"]
mod projects;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::Receiver;
use gpui_kit::{
    AnyWindowHandle, AppContext, Context, HeadlessAppContext, ScrollDelta, Window,
    base::Root,
    component::{Theme, ThemeMode},
    platform, point, px, size,
    test::TestWindowExt,
};
use jiff::{SignedDuration, Timestamp};
use rampe_core::TokenTrouble;
use rampe_core::cleanup::{LastCleanup, OverLimit};
use rampe_core::linked::{Linked, Preparation};
use rampe_core::model::Id;
use rampe_core::repositories::LinkedRepository;
use rampe_core::run::MadeHere;
use rampe_core::store::Store;
use rampe_core::token::{Advice, TokenState};
use rampe_server::{Access, Config, Server};
use rampe_ui::engine::{Engine, Event, Pace};
use rampe_ui::model::{
    Activity, Ahead, Cleanup, Intent, Library, Release, Run, Sending, Snapshot, SourceKind, State,
    Step, Where,
};
use rampe_ui::repository::{Repository, Standing};
use rampe_ui::settings::{Changing, Saving};
use rampe_ui::view::{Launcher, Section};
use rampe_ui::{app, assets::Assets};

type Look = Box<dyn Fn(&mut Launcher, &mut Window, &mut Context<Launcher>)>;
type Press = fn(&mut Window, &mut gpui_kit::App);

/// What the window knows, where it looks, and what is pressed then.
struct Scene {
    name: &'static str,
    data: Snapshot,
    look: Look,
    press: Press,
    size: (f32, f32),
    /// What the window knows after the press, if that is something else.
    then: Option<Snapshot>,
}

const SIZE: (f32, f32) = (1080., 740.);
const SELECT_ALL: &str = match cfg!(target_os = "macos") {
    true => "cmd-a",
    false => "ctrl-a",
};
/// Shown in place of the port on loopback.
const URL: &str = "https://lab.example.com:8449";

fn main() {
    let mut args = std::env::args().skip(1).map(PathBuf::from);
    let (Some(store), Some(served), Some(out)) = (args.next(), args.next(), args.next()) else {
        eprintln!("usage: shot STORE SERVED DIRECTORY");
        std::process::exit(2);
    };
    let key = serve(&served, &store);
    std::fs::create_dir_all(&out).expect("create the output directory");
    // Parts of names, for whoever works on one page: `SHOT_ONLY=project,branch`.
    let only = std::env::var("SHOT_ONLY").unwrap_or_default();
    let all = scenes(&store, &served, &key);
    for scene in all
        .iter()
        .filter(|scene| only.split(',').any(|part| scene.name.contains(part)))
    {
        for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            let path = out.join(format!("{}-{suffix}.png", scene.name));
            render(scene, mode).save(&path).expect("write the PNG");
            println!("{}", path.display());
        }
    }
}

/// Serves a store, makes the other one trust it, and says its public key.
fn serve(served: &Path, store: &Path) -> String {
    let served = Store::open(served).expect("open the served store");
    let key = served.public_key().expect("the key of the served store");
    let config = Config {
        listen: "127.0.0.1:0".parse().expect("an address"),
        access: Access::Unauthenticated,
    };
    let server = Server::bind(served, config).expect("listen on loopback");
    let url = format!("http://{}", server.address().expect("the port"));
    let linked = Linked::new(
        "lab".parse().expect("a name"),
        url.parse().expect("the URL"),
        vec![key.clone()],
    );
    std::thread::spawn(move || server.run());
    let store = Store::open(store).expect("open the store");
    store.add_source(&linked).expect("trust the server");
    key.to_string()
}

/// Waits until the engine says something that fits.
#[track_caller]
fn until(events: &Receiver<Event>, fits: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = None;
    while Instant::now() < end {
        match events.try_recv() {
            Ok(Event::Changed(data)) if fits(&data) => return *data,
            Ok(Event::Changed(data)) => last = Some(data),
            Ok(Event::Notice(notice)) => println!("{}", notice.text),
            Ok(Event::Leaving(_)) => {}
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    if let Some(data) = last {
        for run in data.all_runs().iter().take(3) {
            let (id, title, running) = (&run.id, &run.title, run.is_running());
            println!(
                "run {id} of {title}: running {running}, {}, {:?}",
                run.outcome(),
                run.sending
            );
        }
        println!("the log that is shown: {:?}", data.log);
    }
    panic!("this state never came")
}

fn release<'a>(data: &'a Snapshot, title: &str) -> &'a Release {
    let found = data.releases().iter().find(|r| r.title.starts_with(title));
    found.unwrap_or_else(|| panic!("no release {title}"))
}

fn on_release(data: &Snapshot, title: &str) -> Look {
    let id = release(data, title).id.clone();
    Box::new(move |view, window, cx| view.show_release(id.clone(), window, cx))
}

fn on_section(section: Section) -> Look {
    Box::new(move |view, window, cx| view.go(section, window, cx))
}

fn on_run(id: Id) -> Look {
    Box::new(move |view, window, cx| view.show_run(id.clone(), window, cx))
}

/// The profile of whoever draws the pictures has nothing to do with them.
fn start(root: &Path) -> (Engine, Receiver<Event>) {
    use std::os::unix::fs::PermissionsExt;
    let shell = root.with_extension("shell");
    std::fs::write(&shell, "#!/bin/sh\neval \"$3\"\n").expect("write the shell");
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&shell, executable).expect("make it a program");
    Engine::start_with(root.to_owned(), Pace::default(), shell)
}

fn scenes(root: &Path, served: &Path, key: &str) -> Vec<Scene> {
    let (engine, events) = start(root);
    until(&events, |d| d.servers.iter().any(|s| s.answer.is_some()));
    engine.send(Intent::Measure);
    let data = until(&events, |d| {
        d.storage.len() == 2 && d.storage.iter().all(|p| p.kept.is_some())
    });
    let scene = |name, data: &Snapshot, look: Look| Scene {
        name,
        data: data.clone(),
        look,
        press: |_, _| {},
        size: SIZE,
        then: None,
    };
    // Reads the log of a run as the window would.
    let with_log = |pick: &dyn Fn(&Run) -> bool| {
        let run = data.all_runs().iter().find(|r| pick(r)).expect("the run");
        engine.send(Intent::ShowLog(Some(run.id.clone())));
        let data = until(&events, |d| {
            d.log.as_ref().is_some_and(|(id, _)| *id == run.id)
        });
        (data, run.id.clone())
    };
    let nothing = |name, library| Scene {
        name,
        data: Snapshot {
            library,
            ..Snapshot::default()
        },
        look: Box::new(|_, _, _| {}),
        press: |_, _| {},
        size: SIZE,
        then: None,
    };

    let mut scenes = vec![
        Scene {
            press: |window, cx| window.click(("variant", 1usize), cx),
            ..scene("01-release", &data, on_release(&data, "Painted garden"))
        },
        Scene {
            size: (860., 520.),
            ..scene(
                "02-release-small",
                &data,
                on_release(&data, "Painted garden"),
            )
        },
        scene("05-refused", &data, on_release(&data, "Refused")),
        scene("06-expired", &data, on_release(&data, "Doors remember")),
        scene("07-other-platform", &data, on_release(&data, "A clock for")),
        scene(
            "59-other-platform-source",
            &data,
            on_release(&data, "A clock that"),
        ),
        scene(
            "60-needs-building",
            &data,
            on_release(&data, "A clock to build yourself"),
        ),
        scene(
            "61-built-elsewhere",
            &data,
            on_release(&data, "A clock to build over"),
        ),
        Scene {
            press: |window, cx| {
                window.click("search", cx);
                window.input("er", cx);
            },
            ..scene("08-search", &data, on_release(&data, "Camera"))
        },
        Scene {
            press: |window, cx| window.click("more", cx),
            ..scene("09-more", &data, on_release(&data, "Two players"))
        },
    ];
    let (seen, run) = with_log(&|r| !r.note.is_empty());
    scenes.push(scene("10-run", &seen, on_run(run)));
    let (seen, run) = with_log(&|r| r.outcome().starts_with("Ended"));
    scenes.push(scene("11-run-failed", &seen, on_run(run)));
    // A build on this computer, and a start of what it made.
    for (name, made) in [
        ("62-run-build", MadeHere::Build),
        ("63-run-built-here", MadeHere::Run),
    ] {
        let (seen, run) = with_log(&|r| r.made_here == Some(made));
        scenes.push(scene(name, &seen, on_run(run)));
    }
    scenes.push(scene(
        "64-release-built-here",
        &data,
        on_release(&data, "A clock that was built"),
    ));
    scenes.push(Scene {
        size: (1080., 1640.),
        ..scene("12-storage", &data, on_section(Section::Storage))
    });
    scenes.push(Scene {
        press: |window, cx| window.click(("remove", 1usize), cx),
        ..scene("13-remove", &data, on_section(Section::Storage))
    });

    // An app that is running, and one that has just ended.
    let garden = release(&data, "Painted garden").clone();
    let play = |action: usize| {
        let details = garden.details.as_ref().expect("a verified release");
        engine.send(Intent::Play {
            release: garden.id.clone(),
            action: details.actions[action].id.clone(),
            variant: Some(details.variants[0].id.clone()),
        });
    };
    let last_run = |d: &Snapshot| d.all_runs().first().filter(|r| r.here).cloned();
    play(0);
    let running = until(&events, |d| last_run(d).is_some_and(|r| r.is_running()));
    scenes.push(scene(
        "03-running",
        &running,
        on_release(&running, "Painted"),
    ));
    std::thread::sleep(Duration::from_secs(1));
    engine.send(Intent::Stop(last_run(&running).expect("a run").id));
    until(&events, |d| last_run(d).is_some_and(|r| !r.is_running()));
    play(1);
    let ended = until(&events, |d| {
        d.release(&garden.id).is_some_and(Release::can_start)
            && last_run(d).is_some_and(|r| !r.is_running() && r.outcome() == "Finished")
    });
    scenes.push(Scene {
        press: |window, cx| {
            window.click("note-area", cx);
            window.input("Slower past the fountain, please.", cx);
        },
        ..scene("04-just-ended", &ended, on_release(&ended, "Painted"))
    });

    scenes.push(nothing(
        "14-no-store",
        Library::Missing("/home/demo/.local/share/rampe".into()),
    ));
    scenes.push(nothing("15-no-releases", Library::Open(Vec::new())));
    scenes.push(nothing(
        "16-broken-store",
        Library::Broken {
            store: "/home/demo/.local/share/rampe".into(),
            reason: "It has format 2, this Rampe needs format 1. Update Rampe.".into(),
        },
    ));

    // A release of the build server: there, on the way, and played.
    let rain = release(&data, "Rain on").clone();
    scenes.push(scene("17-available", &data, on_release(&data, "Rain on")));
    let mut download = data.clone();
    if let Library::Open(releases) = &mut download.library {
        let found = releases.iter_mut().find(|r| r.id == rain.id);
        // Loopback is too fast to see it for real.
        found.expect("the release").state = State::Downloading {
            have: 9_200_000,
            size: 14_800_000,
            stopping: false,
        };
    }
    scenes.push(scene(
        "18-downloading",
        &download,
        on_release(&download, "Rain on"),
    ));
    // What happens to it while nobody asks.
    let ahead = |ahead: Ahead, state: State| {
        let mut data = data.clone();
        if let Library::Open(releases) = &mut data.library {
            let found = releases.iter_mut().find(|r| r.id == rain.id);
            let found = found.expect("the release");
            (found.ahead, found.state) = (Some(ahead), state);
        }
        data
    };
    for (name, what, state) in [
        (
            "47-preparing",
            Ahead::Now {
                have: 9_200_000,
                size: 14_800_000,
            },
            State::Available,
        ),
        ("48-prepared", Ahead::Done, State::Ready),
        ("49-no-room", Ahead::NoRoom, State::Available),
        (
            "50-not-prepared",
            Ahead::Failed("The build server didn't answer in time.".into()),
            State::Available,
        ),
        ("56-disk-full", Ahead::DiskFull, State::Available),
        ("57-stopped", Ahead::Stopped, State::Available),
    ] {
        let data = ahead(what, state);
        scenes.push(scene(name, &data, on_release(&data, "Rain on")));
    }
    let mut cleaned = data.clone();
    if let Some(Ok(kept)) = &mut cleaned.storage[0].kept {
        kept.settings.automatic = true;
        kept.last_cleanup = Some(LastCleanup {
            at: Timestamp::now() - SignedDuration::from_mins(12),
            automatic: true,
            expired: 3,
            freed: 214_000_000,
        });
    }
    scenes.push(scene(
        "51-storage-by-itself",
        &cleaned,
        on_section(Section::Storage),
    ));
    let trust = format!("rampe://source?url={URL}&key={key}&name=workshop");
    let trust: rampe_core::link::Link = trust.parse().expect("a link");
    let mut unknown = data.clone();
    unknown.servers.clear();
    scenes.push(scene(
        "19-trust",
        &unknown,
        Box::new(move |view, window, cx| view.open(trust.clone(), window, cx)),
    ));
    engine.send(Intent::Download(rain.id.clone()));
    until(&events, |d| {
        d.release(&rain.id).is_some_and(Release::can_start)
    });
    engine.send(Intent::Play {
        release: rain.id.clone(),
        action: "play".parse().expect("an id"),
        variant: None,
    });
    let running = until(&events, |d| last_run(d).is_some_and(|r| r.is_running()));
    std::thread::sleep(Duration::from_secs(1));
    engine.send(Intent::Stop(last_run(&running).expect("a run").id));
    let ended = until(&events, |d| {
        last_run(d).is_some_and(|r| !r.is_running() && r.sending == Some(Sending::Sent))
    });
    // The run has just ended, so this looks for itself: at its release, with the cursor in the note.
    scenes.push(scene("20-asks-for-a-note", &ended, Box::new(|_, _, _| {})));
    // It ends while somebody writes about another one, and leaves them alone.
    let both = only_latest(ended.clone(), 2);
    let running = only_latest(running, 2);
    scenes.push(scene(
        "32-ended-meanwhile",
        &running,
        Box::new(move |view, window, cx| view.show(both.clone(), window, cx)),
    ));
    let run = last_run(&ended).expect("a run").id;
    engine.send(Intent::ShowLog(Some(run.clone())));
    let with_run = |data: &Snapshot, change: &dyn Fn(&mut Run)| {
        let mut data = data.clone();
        let mut runs = data.runs.iter_mut().flatten();
        change(runs.find(|r| r.id == run).expect("the run"));
        data
    };
    let seen = until(&events, |d| {
        d.log.as_ref().is_some_and(|(id, _)| *id == run)
    });
    let failed = with_run(&seen, &|run| {
        run.sending = Some(Sending::Failed {
            reason: "lab didn't answer within 10 seconds".into(),
            again: true,
        });
    });
    scenes.push(scene("21-report-failed", &failed, on_run(run.clone())));
    let text = "The rain feels close under the arcade. In the open it is too quiet.";
    engine.send(Intent::SaveNote(run.clone(), text.into()));
    let noted = until(&events, |d| {
        d.run(&run)
            .is_some_and(|r| r.note_sending == Some(Sending::Sent))
    });
    scenes.push(scene("28-note-sent", &noted, on_run(run.clone())));
    let away = with_run(&noted, &|run| {
        run.note_sending = Some(Sending::Failed {
            reason: "lab didn't answer within 10 seconds".into(),
            again: true,
        });
    });
    scenes.push(scene("29-note-waits", &away, on_run(run.clone())));
    let old = with_run(&noted, &|run| {
        run.note_sending = Some(Sending::ServerTooOld {
            reason: "the Rampe there is older and can't do this yet. Update it there first".into(),
        });
    });
    scenes.push(scene("30-server-too-old", &old, on_run(run.clone())));
    // The same run as the build server shows it.
    let (there, news) = start(served);
    there.send(Intent::ShowLog(Some(run.clone())));
    let arrived = until(&news, |d| {
        d.run(&run).is_some_and(|r| r.note_arrived.is_some())
            && d.log.as_ref().is_some_and(|(id, _)| *id == run)
    });
    scenes.push(scene("31-note-arrived", &arrived, on_run(run.clone())));
    let mut away = data.clone();
    let reason = "Can't reach lab.example.com. Is that computer on, and Tailscale connected here?";
    away.servers[0].answer = Some(Err(reason.into()));
    for place in &mut away.storage {
        if place.at != Where::Here {
            place.kept = Some(Err(reason.into()));
        }
    }
    scenes.push(scene(
        "22-server-away",
        &away,
        on_release(&away, "Swallows"),
    ));
    scenes.push(Scene {
        size: (1080., 1300.),
        ..scene("23-storage-away", &away, on_section(Section::Storage))
    });

    // Choosing a variant.
    scenes.push(scene(
        "24-variant-default",
        &data,
        on_release(&data, "One lantern"),
    ));
    scenes.push(scene(
        "25-variant-required",
        &data,
        on_release(&data, "Which one"),
    ));
    scenes.push(scene(
        "26-variant-per-action",
        &data,
        on_release(&data, "The camera looks"),
    ));
    scenes.push(scene(
        "27-revision",
        &data,
        on_release(&data, "The lantern casts"),
    ));

    scenes.extend(settings(&data, &away, key));
    scenes.extend(repositories(root, &data, key));
    scenes.extend(building(root, &engine, &events));
    scenes.extend(projects::scenes(&data));
    scenes.extend(branches::scenes(&data));

    // Paths and ports of this computer have no place in a picture.
    for scene in &mut scenes {
        if scene.name != "32-ended-meanwhile" {
            scene.data = only_latest(scene.data.clone(), 1);
        }
        if let Some((_, log)) = &mut scene.data.log {
            let lines = log.lines().map(|line| match line.starts_with("[rampe: PATH=") {
                true => {
                    "[rampe: PATH=/opt/homebrew/bin:/home/demo/.local/bin:/usr/bin:/bin, from the login shell /bin/zsh]"
                }
                false => line,
            });
            *log = lines.collect::<Vec<_>>().join("\n");
        }
        for server in &mut scene.data.servers {
            server.url = URL.replace("lab", server.name.as_str());
        }
        for place in &mut scene.data.storage {
            place.location = match &place.at {
                Where::Here => "/home/demo/.local/share/rampe".into(),
                Where::Server(name) => URL.replace("lab", name.as_str()),
            };
        }
    }
    scenes
}

/// From a release that nobody may build to one that was built here, all of it for real.
fn building(root: &Path, engine: &Engine, events: &Receiver<Event>) -> Vec<Scene> {
    const TITLE: &str = "Tiles that follow";
    let scene = |name, data: &Snapshot| Scene {
        name,
        data: data.clone(),
        look: on_release(data, TITLE),
        press: |_, _| {},
        size: SIZE,
        then: None,
    };
    let mut scenes = Vec::new();
    let data = until(events, |d| !d.releases().is_empty());
    let id = release(&data, TITLE).id.clone();
    scenes.push(scene("65-building-not-allowed", &data));
    let ask: Press = |window, cx| window.click("allow-building", cx);
    scenes.push(Scene {
        press: ask,
        ..scene("66-allow-building", &data)
    });
    scenes.push(Scene {
        press: ask,
        size: (860., 520.),
        ..scene("67-allow-building-small", &data)
    });
    let source = data.source(&id.source).expect("its source");
    let question = source.question.clone().expect("a question");
    engine.send(Intent::AllowBuilding(Box::new(question)));
    let allowed = until(events, |d| {
        d.release(&id).is_some_and(Release::can_build) && d.storage.iter().all(|p| p.kept.is_some())
    });
    scenes.push(scene("68-build", &allowed));
    scenes.push(Scene {
        size: (860., 1000.),
        ..scene("69-build-narrow", &allowed)
    });
    let mut fetching = allowed.clone();
    if let Library::Open(releases) = &mut fetching.library {
        let found = releases.iter_mut().find(|r| r.id == id);
        let step = Step::Source {
            have: 410_000,
            size: 640_000,
        };
        // Loopback is too fast to see it for real.
        found.expect("the release").activity = Some(Activity::Building {
            step,
            stopping: false,
        });
    }
    scenes.push(scene("70-build-source", &fetching));

    let hold = |name: &str| std::fs::write(root.join(name), "").expect("write a mark");
    let let_go = |name: &str| std::fs::remove_file(root.join(name)).expect("remove a mark");
    let build = |again| {
        engine.send(Intent::Build {
            release: id.clone(),
            again,
        })
    };
    // Everything that the window shows of the last build, with this at the end of its log. What is
    // still to come about the build before it doesn't count.
    let before = RefCell::new(None);
    let last = |running: bool, end: &str| {
        let last = |d: &Snapshot| {
            let run = d.all_runs().first().filter(|r| r.is_build());
            run.filter(|r| Some(&r.id) != before.borrow().as_ref())
                .cloned()
        };
        let data = until(events, |d| {
            last(d).is_some_and(|r| r.here && r.is_running() == running)
                && d.release(&id)
                    .is_some_and(|r| r.activity.is_some() == running)
        });
        engine.send(Intent::ShowLog(last(&data).map(|r| r.id)));
        let data = until(events, |d| {
            last(d).is_some_and(|r| r.is_running() == running && r.sending != Some(Sending::Now))
                && d.log.as_ref().is_some_and(|(_, log)| log.contains(end))
        });
        if !running {
            let ended = last(&data).map(|r| r.id);
            before.replace(ended);
        }
        data
    };
    hold("demo-hold");
    hold("demo-fail");
    build(false);
    let running = last(true, "pattern_40");
    scenes.push(scene("71-building", &running));
    scenes.push(Scene {
        press: |window, cx| {
            let up = ScrollDelta::Pixels(point(px(0.), px(330.)));
            window.scroll("log", up, cx);
        },
        ..scene("72-building-scrolled", &running)
    });
    let_go("demo-hold");
    let failed = last(false, "1 error generated");
    let_go("demo-fail");
    scenes.push(Scene {
        size: (1080., 900.),
        ..scene("73-build-failed", &failed)
    });
    hold("demo-hold");
    build(false);
    last(true, "pattern_40");
    engine.send(Intent::StopBuild(id.clone()));
    scenes.push(scene("74-build-stopped", &last(false, "pattern_40")));
    let_go("demo-hold");
    build(false);
    let built = last(false, "Done");
    scenes.push(scene("75-built", &built));
    scenes.push(Scene {
        press: |window, cx| window.click("more", cx),
        ..scene("76-built-more", &built)
    });
    let mut settings = built.clone();
    settings.storage.truncate(1);
    scenes.push(Scene {
        look: on_section(Section::Settings),
        size: (1080., 1500.),
        ..scene("77-settings-building", &settings)
    });
    scenes.push(Scene {
        look: on_section(Section::Settings),
        size: (860., 1500.),
        ..scene("78-settings-building-narrow", &settings)
    });
    scenes
}

/// The page for decisions. What needs a build server that allows more, is older or is away is said
/// here, because the only one there is allows nothing special.
fn settings(data: &Snapshot, away: &Snapshot, key: &str) -> Vec<Scene> {
    const WIDE: (f32, f32) = (1080., 1960.);
    let changing = |data: &Snapshot, to: Changing| {
        let mut data = data.clone();
        for place in &mut data.storage {
            if let (Where::Server(_), Some(Ok(kept))) = (&place.at, &mut place.kept) {
                kept.changing = to;
            }
        }
        data
    };
    let scene = |name, data: &Snapshot, press: Press, size| Scene {
        name,
        data: data.clone(),
        look: on_section(Section::Settings),
        press,
        size,
        then: None,
    };
    let mut usual = changing(data, Changing::Allowed);
    usual.servers[0].preparing.new_apps = Preparation::Newest;
    let mut two = changing(data, Changing::TooOld);
    let mut second = away.servers[0].clone();
    let name: Id = "workshop".parse().expect("a name");
    second.name = name.clone();
    second.answered = Some(Timestamp::now() - Duration::from_secs(3 * 60 * 60));
    second.reports = false;
    second.keys = vec!["7c0f3a9be4d2586110fe92b7ac4d38e5".into()];
    let reason =
        "Can't reach workshop.example.com. Is that computer on, and Tailscale connected here?";
    second.answer = Some(Err(reason.into()));
    let mut place = away.storage[1].clone();
    place.kept = Some(Err(reason.into()));
    (place.at, place.name) = (Where::Server(name.clone()), name.to_string());
    two.servers.push(second);
    if let Some(at) = two.sources.iter().position(|s| s.name.as_str() == "lab") {
        let mut source = two.sources[at].clone();
        source.name = name.clone();
        two.sources.insert(at + 1, source);
    }
    two.storage.push(place);
    let empty = Snapshot {
        library: Library::Missing("/home/demo/.local/share/rampe".into()),
        ..Snapshot::default()
    };
    let mut played = usual.clone();
    if let Ok(runs) = &mut played.runs {
        for run in runs.iter_mut().take(2) {
            run.release.source = usual.servers[0].name.clone();
        }
    }
    // One that stays over its limit, and one where nothing can go.
    let mut stuck = usual.clone();
    if let Some(Ok(kept)) = &mut stuck.storage[0].kept {
        kept.settings.policy.max_total_mb = 1000;
        kept.cleanup.over_limit = true;
        kept.cleanup.over = Some(OverLimit {
            limit: 1_000_000_000,
            by: 412_000_000,
            pinned: 236_000_000,
            used_lately: 731_000_000,
            ..OverLimit::default()
        });
    }
    if let Some(Ok(kept)) = &mut stuck.storage[1].kept
        && let Some(first) = kept.items.first_mut()
    {
        first.title = first.release.release.to_string();
        first.why = "Stays until you remove it, its record can't be read".into();
        first.bytes = 0;
        for item in &mut kept.items[1..] {
            item.why = "Stays while another record can't be read".into();
        }
        kept.cleanup = Cleanup {
            blocked_by: vec![kept.items[0].release.clone()],
            ..Cleanup::default()
        };
    }
    let mut saved = usual.clone();
    saved.storage[0].saving = Some(Saving::Saved);
    // It went away while somebody was changing something.
    let mut unsaved = usual.clone();
    let reason = "Can't reach lab.example.com. Is that computer on, and Tailscale connected here?";
    unsaved.servers[0].answer = Some(Err(reason.into()));
    unsaved.storage[1].outdated = Some(reason.into());
    let outdated = unsaved.clone();
    unsaved.storage[1].saving = Some(Saving::Failed(reason.into()));
    // The next one waits for a disk with more on it than it should have.
    let mut waiting = usual.clone();
    if let Library::Open(releases) = &mut waiting.library {
        let lab = &usual.servers[0].name;
        let next = releases
            .iter_mut()
            .find(|r| r.id.source == *lab && r.state == State::Available);
        next.expect("a release").ahead = Some(Ahead::DiskFull);
    }
    let mut trusting = data.clone();
    trusting.servers.clear();
    trusting.storage.truncate(1);
    let link = format!("rampe://source?url={URL}&key={key}&name=workshop");
    vec![
        scene("33-settings", &usual, |_, _| {}, WIDE),
        scene("34-settings-top", &usual, |_, _| {}, SIZE),
        scene("58-settings-disk-full", &waiting, |_, _| {}, WIDE),
        scene("35-settings-narrow", &usual, |_, _| {}, (860., 2040.)),
        scene("36-settings-small", &usual, |_, _| {}, (860., 520.)),
        scene("37-settings-empty", &empty, |_, _| {}, SIZE),
        scene("38-settings-two", &two, |_, _| {}, (1080., 2560.)),
        scene("39-settings-two-narrow", &two, |_, _| {}, (860., 2660.)),
        scene(
            "40-settings-bad-link",
            &usual,
            |window, cx| {
                window.click("link", cx);
                window.input(
                    "rampe://source?url=https://lab.example.com:8449&name=lab",
                    cx,
                );
                window.press("enter", cx);
            },
            SIZE,
        ),
        Scene {
            look: Box::new(move |view, window, cx| {
                view.go(Section::Settings, window, cx);
                view.open(link.parse().expect("a link"), window, cx);
            }),
            ..scene("41-settings-trust", &trusting, |_, _| {}, SIZE)
        },
        scene(
            "42-settings-rename",
            &two,
            |window, cx| {
                window.click("rename-lab", cx);
                window.render_frame(cx);
                window.press(SELECT_ALL, cx);
                window.input("workshop", cx);
                window.press("enter", cx);
            },
            SIZE,
        ),
        scene(
            "43-settings-remove",
            &played,
            |window, cx| window.click("forget-lab", cx),
            SIZE,
        ),
        scene(
            "44-settings-number",
            &usual,
            |window, cx| {
                window.click("keep-newest", cx);
                window.press(SELECT_ALL, cx);
                window.input("0", cx);
                window.press("enter", cx);
            },
            WIDE,
        ),
        scene(
            "45-settings-saved",
            &saved,
            |window, cx| {
                window.click("keep-days", cx);
                window.press("end", cx);
                window.input("0", cx);
                window.press("enter", cx);
            },
            WIDE,
        ),
        scene(
            "46-settings-not-allowed",
            &changing(data, Changing::NotAllowed),
            |_, _| {},
            WIDE,
        ),
        scene("52-settings-stuck", &stuck, |_, _| {}, (1080., 2040.)),
        Scene {
            look: on_section(Section::Storage),
            ..scene("53-storage-stuck", &stuck, |_, _| {}, (1080., 1700.))
        },
        scene(
            "54-settings-not-saved",
            &unsaved,
            |window, cx| {
                window.click("keep-newest-lab", cx);
                window.press(SELECT_ALL, cx);
                window.input("8", cx);
                window.press("enter", cx);
            },
            WIDE,
        ),
        Scene {
            look: on_section(Section::Storage),
            ..scene("55-storage-outdated", &outdated, |_, _| {}, (1080., 1700.))
        },
    ]
}

/// Repositories on GitHub in every state. Said here, because the pictures ask nobody.
fn repositories(root: &Path, data: &Snapshot, key: &str) -> Vec<Scene> {
    const WIDE: (f32, f32) = (1080., 1500.);
    let store = Store::open(root).expect("open the store");
    let place = root.display().to_string();
    let now = Timestamp::now();
    let repository = |name: &str, repository: &str, standing| {
        let linked = LinkedRepository::new(
            name.parse().expect("a name"),
            repository.parse().expect("a repository"),
            vec![key.parse().expect("a key")],
        );
        let mut advice = Advice::new(&store, &linked);
        // Paths of this computer have no place in a picture.
        advice.kept = advice.kept.replace(&place, "/home/demo/.local/share/rampe");
        Repository {
            name: linked.name.clone(),
            linked: Some(linked),
            standing,
            looking: false,
            answered: Some(now - SignedDuration::from_mins(3)),
            token: None,
            advice: Some(advice),
        }
    };
    // What the build server has, as if it were in a repository.
    let mut usual = data.clone();
    usual.servers.clear();
    usual.storage.truncate(1);
    let apps: Id = "apps".parse().expect("a name");
    let lab: Id = "lab".parse().expect("a name");
    if let Library::Open(releases) = &mut usual.library {
        for release in releases.iter_mut().filter(|r| r.id.source == lab) {
            release.id.source = apps.clone();
        }
    }
    for run in usual.runs.iter_mut().flatten() {
        if run.release.source == lab {
            run.release.source = apps.clone();
            (run.sending, run.note_sending, run.reports) = (None, None, false);
        }
    }
    for source in usual.sources.iter_mut().filter(|s| s.name == lab) {
        source.name = apps.clone();
        source.kind = SourceKind::Repository("example/apps".into());
    }
    let answered = Standing::Answered(None);
    usual.repositories = vec![repository("apps", "example/apps", answered.clone())];
    let with = |standing: Standing, token: bool| {
        let mut data = usual.clone();
        let apps = &mut data.repositories[0];
        apps.standing = standing;
        apps.token = token.then(|| TokenState {
            set: Some(now - SignedDuration::from_hours(24 * 5)),
            problem: None,
        });
        data
    };
    let private = with(answered.clone(), true);
    let missing = with(Standing::Token(TokenTrouble::Missing), false);
    let refused = with(Standing::Token(TokenTrouble::Refused), true);
    let rests = Standing::Rests(now + SignedDuration::from_mins(24));
    let mut looking = with(answered.clone(), false);
    looking.repositories[0].looking = true;

    // Beside a build server, and each with something else.
    let mut several = data.clone();
    several.storage.truncate(1);
    let failed = "GitHub, example/games: it didn't answer in time.";
    let unreadable = "/home/demo/.local/share/rampe/github/old.toml: it names no key.";
    let mut broken = repository(
        "old",
        "example/old",
        Standing::Unreadable(unreadable.into()),
    );
    broken.linked = None;
    several.repositories = vec![
        repository("apps", "example/apps", rests.clone()),
        repository("games", "example/games", Standing::Failed(failed.into())),
        repository("lab", "example/lab", Standing::NameTaken),
        broken,
    ];
    let mut questions = usual.sources.clone();
    questions.retain(|s| s.name == apps);
    if let Some(mut games) = questions.first().cloned() {
        games.name = "games".parse().expect("a name");
        questions.push(games);
    }
    several.sources.splice(0..0, questions);

    let empty = |data: &Snapshot| Snapshot {
        library: Library::Open(Vec::new()),
        ..data.clone()
    };
    let scene = |name, data: &Snapshot, press: Press, size| Scene {
        name,
        data: data.clone(),
        look: on_section(Section::Settings),
        press,
        size,
        then: None,
    };
    let field: Press = |window, cx| window.click("set-token-apps", cx);
    // Ends in nothing that a real one has.
    let classic: Press = |window, cx| {
        window.click("set-token-apps", cx);
        window.render_frame(cx);
        window.input("ghp_EXAMPLE_EXAMPLE_EXAMPLE_EXAMPLE", cx);
    };
    let lines: Press = |window, cx| {
        window.click("set-token-apps", cx);
        window.render_frame(cx);
        window.input("two words", cx);
        window.press("enter", cx);
    };
    let link = format!("rampe://source?repository=example/apps&key={key}&name=apps");
    let trust = move |data: &Snapshot, name| {
        let link = link.clone();
        Scene {
            look: Box::new(move |view, window, cx| {
                view.go(Section::Settings, window, cx);
                view.open(link.parse().expect("a link"), window, cx);
            }),
            ..scene(name, data, |_, _| {}, SIZE)
        }
    };
    let mut nobody = usual.clone();
    nobody.repositories.clear();
    let mut other = usual.clone();
    if let Some(linked) = &mut other.repositories[0].linked {
        let another = format!("ed25519:{}", "5a".repeat(32));
        linked.keys = another.parse().into_iter().collect();
    }
    let mut releases = vec![
        ("89-release-repository", &private, SIZE),
        ("90-release-token", &refused, SIZE),
    ]
    .into_iter()
    .map(|(name, data, size)| Scene {
        look: on_release(data, "Swallows"),
        ..scene(name, data, |_, _| {}, size)
    })
    .collect::<Vec<_>>();
    let nothing = empty(&missing);
    releases.push(Scene {
        look: on_section(Section::Releases),
        ..scene("91-no-releases-token", &nothing, |_, _| {}, SIZE)
    });
    let mut scenes = vec![
        scene("79-repository", &usual, |_, _| {}, WIDE),
        scene("80-repository-narrow", &private, |_, _| {}, (860., 1600.)),
        scene("81-repository-private", &missing, |_, _| {}, SIZE),
        scene("82-token", &missing, field, (1080., 940.)),
        scene("83-token-narrow", &missing, field, (860., 940.)),
        scene("84-token-classic", &refused, classic, (1080., 940.)),
        scene("85-token-refused-here", &missing, lines, (1080., 940.)),
        scene("86-repository-looking", &looking, |_, _| {}, SIZE),
        scene("87-repositories", &several, |_, _| {}, (1080., 2300.)),
        trust(&nobody, "88-trust-repository"),
        trust(&other, "92-trust-another-key"),
        scene(
            "93-remove-repository",
            &private,
            |window, cx| window.click("forget-apps", cx),
            SIZE,
        ),
        scene(
            "94-remove-token",
            &private,
            |window, cx| window.click("remove-token-apps", cx),
            SIZE,
        ),
    ];
    scenes.append(&mut releases);
    scenes
}

/// All scenes come from one engine, which has started more than somebody would who sees them. Only
/// its last runs count as started from the window.
fn only_latest(mut data: Snapshot, count: usize) -> Snapshot {
    let runs = data.runs.iter_mut().flatten().filter(|r| r.here);
    runs.skip(count).for_each(|r| r.here = false);
    data
}

fn render(scene: &Scene, mode: ThemeMode) -> image::RgbaImage {
    let mut cx = HeadlessAppContext::with_platform(
        platform::current_platform(true).text_system(),
        Arc::new(Assets),
        platform::current_headless_renderer,
    );
    cx.update(|cx| {
        app::prepare(cx);
        Theme::change(mode, None, cx);
    });
    let mut launcher = None;
    let (width, height) = scene.size;
    let window: AnyWindowHandle = cx
        .open_window(size(px(width), px(height)), |window, cx| {
            let view = cx.new(|cx| Launcher::new(Rc::new(|_| {}), window, cx));
            view.update(cx, |view, _| view.set_version("Rampe 0.1.0 · 3e4942a606"));
            launcher = Some(view.clone());
            cx.new(|cx| Root::new(view, window, cx))
        })
        .expect("open the offscreen window")
        .into();
    let launcher = launcher.expect("the window was built");
    cx.simulate_window_scale_factor_change(window, 2.);
    cx.run_until_parked();
    cx.update_window(window, |_, window, cx| {
        launcher.update(cx, |view, cx| {
            // Whoever is on a page already isn't told what it says.
            if scene.data.projects != Default::default() {
                (scene.look)(view, window, cx);
            }
            view.show(scene.data.clone(), window, cx);
            (scene.look)(view, window, cx);
        });
        window.render_frame(cx);
        (scene.press)(window, cx);
    })
    .expect("run the scene");
    cx.run_until_parked();
    // What was pressed is answered by now.
    cx.update_window(window, |_, window, cx| {
        let then = scene.then.as_ref().unwrap_or(&scene.data);
        launcher.update(cx, |view, cx| view.show(then.clone(), window, cx));
    })
    .expect("show the answer");
    // Animations run on the test clock. Give each one a frame to start and one to end.
    for _ in 0..4 {
        cx.advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .expect("draw a frame");
    }
    cx.capture_screenshot(window)
        .expect("a Vulkan or Metal renderer")
}
