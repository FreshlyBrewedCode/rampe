//! Draws the window offscreen: `shot STORE DIRECTORY`. No display server, only Vulkan or Metal.
//! `scripts/shot` prepares the store.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_channel::Receiver;
use gpui_kit::{
    AnyWindowHandle, AppContext, Context, HeadlessAppContext, Window,
    base::Root,
    component::{Theme, ThemeMode},
    platform, px, size,
    test::TestWindowExt,
};
use rampe_core::model::Id;
use rampe_core::store::Store;
use rampe_ui::engine::{Engine, Event};
use rampe_ui::model::{Intent, Library, Release, Run, Sending, Snapshot, State};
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
}

const SIZE: (f32, f32) = (1080., 740.);

fn main() {
    let mut args = std::env::args().skip(1).map(PathBuf::from);
    let (Some(store), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: shot STORE DIRECTORY");
        std::process::exit(2);
    };
    std::fs::create_dir_all(&out).expect("create the output directory");
    for scene in scenes(&store) {
        for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            let path = out.join(format!("{}-{suffix}.png", scene.name));
            render(&scene, mode).save(&path).expect("write the PNG");
            println!("{}", path.display());
        }
    }
}

/// Waits until the engine says something that fits.
fn until(events: &Receiver<Event>, fits: impl Fn(&Snapshot) -> bool) -> Snapshot {
    loop {
        match events.recv_blocking().expect("the engine is running") {
            Event::Changed(data) if fits(&data) => return *data,
            Event::Changed(_) => {}
            Event::Notice(notice) => println!("{}", notice.text),
        }
    }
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

fn scenes(root: &Path) -> Vec<Scene> {
    let (engine, events) = Engine::start(root.to_owned());
    let data = until(&events, |d| d.storage.is_some());
    let scene = |name, data: &Snapshot, look: Look| Scene {
        name,
        data: data.clone(),
        look,
        press: |_, _| {},
        size: SIZE,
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
    scenes.push(scene("12-storage", &data, on_section(Section::Storage)));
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
    scenes.extend(later(&data, &scenes[7].data));
    // Paths of this computer have no place in a picture.
    for scene in &mut scenes {
        for place in scene.data.storage.iter_mut().flatten().flatten() {
            place.location = match Store::default_root() {
                Ok(_) => "/home/demo/.local/share/rampe".into(),
                Err(e) => e.message,
            };
        }
    }
    scenes
}

/// States that only the server client can bring, with made-up data, to see that there is room.
fn later(data: &Snapshot, with_log: &Snapshot) -> Vec<Scene> {
    let mut download = data.clone();
    if let Library::Open(releases) = &mut download.library {
        releases[0].state = State::Downloading(62.);
        releases[1].state = State::Available;
        releases[2].state = State::NeedsBuilding;
    }
    let mut sending = with_log.clone();
    let mut failed = None;
    for (at, run) in sending.runs.iter_mut().flatten().enumerate() {
        run.sending = Some(match at {
            0 => Sending::Failed {
                reason: "the server didn't answer".into(),
            },
            1 => Sending::Unsent,
            _ => Sending::Sent,
        });
        failed.get_or_insert(run.id.clone());
    }
    let failed = failed.expect("a run");
    let scene = |name, data: Snapshot, look| Scene {
        name,
        data,
        look,
        press: |_, _| {},
        size: SIZE,
    };
    vec![
        scene(
            "20-later-downloading",
            download.clone(),
            on_release(&download, "Painted garden"),
        ),
        scene(
            "21-later-available",
            download.clone(),
            on_release(&download, "Softer"),
        ),
        scene("22-later-sending-failed", sending, on_run(failed)),
    ]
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
            view.show(scene.data.clone(), window, cx);
            (scene.look)(view, window, cx);
        });
        window.render_frame(cx);
        (scene.press)(window, cx);
    })
    .expect("run the scene");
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
